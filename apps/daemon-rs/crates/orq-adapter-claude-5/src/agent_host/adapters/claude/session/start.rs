//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 498-783, 1555-1566): the launch, the handshake, the context meter and the
//! CLI's stderr.
use super::super::box_launch::{box_profile_files, remove_box_profile_files, write_box_profile_files};
use super::super::settings_env::{
    ClaudeSettingsEnvsInput, ClaudeSettingsSources, claude_settings_envs, claude_settings_node_options, claude_tool_search_setting,
};
use super::super::stopped_subagents::{SubagentMarkerProblem, clear_subagent_stop_markers};
use super::state::HistoryPrefetch;
use super::{ClaudeSession, ClaudeTeardownInput, cursor_value};
use claude_sdk::{OnStderr, Prompt, QueryParams};
use orq_adapter_claude_1::agent_host::adapters::claude::local_process::claude_lifeline_spawner;
use orq_adapter_claude_2::agent_host::adapters::claude::launch::{BuildClaudeQueryOptionsInput, ClaudeQueryProfile, build_claude_query_options};
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{
    claude_profile_launch_files, remove_claude_profile_launch_files, write_claude_profile_launch_files,
};
use orq_adapter_claude_2::agent_host::adapters::claude::session_tools::{
    ClaudeSessionToolsLaunchKey, CreateClaudeSessionToolsLaunchInput, create_claude_session_tools_launch,
};
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::claude_config_dir;
use orq_adapter_claude_4::agent_host::adapters::claude::deps::CLAUDE_CONTEXT_USAGE_DEADLINE_MS;
use orq_adapter_claude_4::agent_host::adapters::claude::goal_transcript::LocateClaudeTranscriptInput;
use orq_adapter_claude_4::agent_host::adapters::claude::probe::parse_initialization_commands;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_session_tools_2::agent_host::session_tools::launch_home_key;
use orq_agent_host_support_1::agent_host::support::stderr::StderrLineClass;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_agent_host_support_2::agent_host::support::provider_leftovers::{ProviderLeftovers, ProviderLeftoversLogger, ProviderLeftoversOptions};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ProviderSession, ProviderSessionStatus, RuntimeErrorClass, RuntimeSessionExitKind, RuntimeSessionState, SessionExitedPayload,
};
use orq_boxes_remote_1::boxes::remote::fs::project_fs::BoxProjectFs;
use rt::{Error, Promise, Result, path, process};
use serde_json::json;
use std::rc::Rc;

/// The adapter's logger, for the leftover sweep.
struct LeftoversLogger(Rc<dyn AdapterLogger>);
impl ProviderLeftoversLogger for LeftoversLogger {
    fn debug(&self, line: &str) {
        self.0.debug(line, None);
    }
    fn warn(&self, line: &str) {
        self.0.warn(line, None);
    }
}

impl ClaudeSession {
    /// The profile's launch files go: from the box for a box session. Never fails.
    pub(super) async fn remove_profile_files(&self) {
        let files = self.profile_files.borrow().clone();
        let Some(files) = files else { return };
        match &self.options.box_ {
            Some(box_) => remove_box_profile_files(&box_.launch, &files).await,
            None => remove_claude_profile_launch_files(&files).await,
        }
    }

    /// Build the options, start the CLI and wait (bounded) for its handshake. Called once. On a failure the session is closed, its
    /// `session.exited` is out and `on_closed` has run; one before the launch (the session tools, the profile's files) has emitted nothing.
    pub fn start(self: &Rc<Self>) -> Promise<Result<ProviderSession>> {
        let this = self.clone();
        rt::spawn(async move { this.run_start().await })
    }

    async fn run_start(self: &Rc<Self>) -> Result<ProviderSession> {
        let options = &self.options;
        let resume_session_id = self.resume_session_id.borrow().clone();
        // The history read (a worker process for a managed account) and the CLI's handshake are independent, so a resume no longer pays for
        // them in turn.
        if options.prefetch_history
            && self.started_from_cursor
            && let Some(session_id) = resume_session_id.clone()
        {
            // Failure is `read_thread`'s to report.
            let messages = self.read_history_messages(&session_id);
            self.history_prefetch.replace(Some(HistoryPrefetch { session_id, messages }));
        }
        // The thread's manifest (unified MCP §9.4): its tools, instruction block and MCP denials; a new list the daemon pushes later reaches
        // this session in-session (`session_tools.rs`).
        let tools_launch = match options.context.session_tools.clone() {
            Some(session_tools) => {
                let input = CreateClaudeSessionToolsLaunchInput {
                    session_tools,
                    thread_id: self.thread_id.clone(),
                    launch: ClaudeSessionToolsLaunchKey { home: launch_home_key(&options.home), project: options.cwd.clone() },
                    signal: self.session_tools_life.signal(),
                };
                Some(create_claude_session_tools_launch(input).await?)
            }
            None => None,
        };
        self.session_tool_names.replace(tools_launch.as_ref().map_or_else(|| Rc::new(Rc::default) as _, |launch| launch.names.clone()));
        let box_ = options.box_.as_ref();
        let profile_launch = box_.and_then(|box_| box_.profile_launch.as_ref()).or(options.profile_launch.as_ref());
        let profile_files = profile_launch.map(|_| claude_profile_launch_files(&options.context.tmp_dir(), &self.thread_id));
        // boxes: the env the CLI gets decides whether there is a NODE_OPTIONS to carry (a box chat's is the box's tooling, never the host's),
        // and the box's project files are read in the box.
        let cli_env = box_.map_or(&options.env, |box_| &box_.env);
        let sources = match profile_launch {
            None => ClaudeSettingsSources::Global,
            Some(launch) if launch.disable_builtin_tools == Some(true) => ClaudeSettingsSources::Isolated,
            Some(_) => ClaudeSettingsSources::Profile,
        };
        let settings_envs = claude_settings_envs(ClaudeSettingsEnvsInput {
            platform: Some(box_.map_or(process::platform(), |box_| box_.launch.sys().os.as_str()).to_owned()),
            project_fs: box_.map(|box_| Rc::new(BoxProjectFs::new(box_.launch.connection.clone())) as _),
            home: options.env.get("HOME").cloned(),
            ..ClaudeSettingsEnvsInput::new(options.env.clone(), options.cwd.clone(), sources)
        })
        .await;
        let settings_node_options = cli_env.get("NODE_OPTIONS").and_then(|_| claude_settings_node_options(&settings_envs));
        let tool_search_setting = claude_tool_search_setting(&settings_envs, cli_env);
        // A local CLI runs through the host-death lifeline (`local_process.rs`); a box's has its own spawner.
        let spawn_claude_code_process = match box_ {
            Some(box_) => Some(box_.launch.claude_spawner(self.stderr_sink(), &box_.env_unset)),
            None => claude_lifeline_spawner(self.stderr_sink()),
        };
        let built = build_claude_query_options(BuildClaudeQueryOptionsInput {
            auto_compact_limits: options.auto_compact_limits.clone(),
            session_tools: tools_launch.clone(),
            settings_node_options,
            tool_search_setting,
            profile: profile_launch.zip(profile_files.as_ref()).map(|(launch, files)| ClaudeQueryProfile {
                launch: launch.clone(),
                files: box_.map_or_else(|| files.clone(), |box_| box_profile_files(files, &box_.launch)),
            }),
            spawn_claude_code_process,
            bridged_mcp_servers: box_.map(|box_| box_.mcp_servers.clone()),
            model_selection: Some(options.model_selection.clone()),
            on_user_dialog: Some(self.on_user_dialog_callback()),
            stderr: Some(self.stderr_sink()),
            session_id: resume_session_id.is_none().then(|| options.context.ids.uuid()),
            resume: resume_session_id,
            resume_session_at: self.resume_session_at.clone(),
            // boxes: the query runs the box's CLI, in the box's cwd, with the box's env.
            ..BuildClaudeQueryOptionsInput::new(
                box_.map_or(&options.cwd, |box_| &box_.cwd).clone(),
                box_.map_or(&options.executable_path, |box_| &box_.executable_path).clone(),
                cli_env.clone(),
                options.runtime_mode,
                options.models.clone(),
                options.context.attachments_dir(&self.thread_id),
                self.can_use_tool_callback(),
            )
        });
        self.base_permission_mode.set(built.base_permission_mode);
        self.current_model.replace(built.model.clone());
        self.current_effort.set(built.effort);
        self.normalizer.set_expected_model(built.model);
        if let Some(session_id) = &built.options.session_id {
            // A client-supplied session id is honoured verbatim, so the resume cursor exists before the CLI has said anything (fixtures README
            // observation 8).
            self.resume_session_id.replace(Some(session_id.clone()));
        }

        if let (Some(files), Some(contents)) = (profile_files, &built.profile_files) {
            // Before anything is emitted: a failure here fails the start like a bad manifest does.
            let written = match box_ {
                // boxes: a box CLI reads them in the box, at the same (mapped) paths.
                Some(box_) => write_box_profile_files(&box_.launch, &files, contents).await,
                None => write_claude_profile_launch_files(&files, contents).await,
            };
            self.profile_files.replace(Some(files));
            if let Err(error) = written {
                if let Some(launch) = &tools_launch {
                    launch.release();
                }
                self.remove_profile_files().await;
                return Err(Error::new(format!("Could not write the Agent Profile's launch files: {}", error.message())));
            }
        }

        // Spec 2026-11-14 §2: a resumed session's subagents lose the `stoppedByUser` mark a per-task Stop left, before the CLI that would read
        // it starts. Not in a box (see `wants_restart`).
        let marker_problems = match &built.options.resume {
            Some(resume) if box_.is_none() => self.clear_stop_markers(resume).await,
            _ => Vec::new(),
        };

        self.emit(vec![self.normalizer.session_started(options.resume_cursor.as_ref().map(cursor_value), None)]);
        // One row per meta file left as it was: that subagent may still refuse to resume.
        let warnings = marker_problems.iter().map(|problem| {
            let (name, reason) = (path::basename(&problem.path), &problem.reason);
            let message = format!(
                "Could not clear the stop mark in {name}: {reason}. A subagent of this chat that was stopped may refuse to resume."
            );
            self.normalizer.warning(&message, None, None)
        });
        self.emit(warnings.collect());

        // The CLI's MCP servers (and what they start) are stopped at every end of this launch; never the user's work, nor a shared daemon
        // (`support/provider_leftovers.rs`). Not in a box.
        if box_.is_none() {
            self.leftovers.replace(Some(ProviderLeftovers::new(ProviderLeftoversOptions {
                env: options.env.clone(),
                label: "claude".to_owned(),
                logger: Rc::new(LeftoversLogger(options.context.logger.clone())),
                grace_ms: None,
            })));
        }
        let query = match (options.deps.query)(QueryParams { prompt: Prompt::stream(self.prompt_queue.messages()), options: built.options }) {
            Ok(query) => query,
            Err(error) => {
                self.update_record(|record| {
                    record.status = ProviderSessionStatus::Error;
                    record.last_error = Some(error.message().to_owned());
                });
                self.closed.set(true);
                let message = format!("Could not start the Claude CLI: {}", error.message());
                let failed = self.normalizer.error(&message, RuntimeErrorClass::ProviderError, None, None);
                let exited = self.normalizer.session_exited(SessionExitedPayload {
                    reason: Some(error.message().to_owned()),
                    ..SessionExitedPayload::new(false, RuntimeSessionExitKind::Error)
                });
                self.emit(vec![failed, exited]);
                (options.on_closed)(self);
                self.remove_profile_files().await;
                if let Some(box_) = box_ {
                    box_.launch.close().await;
                }
                return Err(error);
            }
        };
        self.query.replace(Some(query.clone()));

        // The message loop starts before the handshake so the frames the CLI emits while initialising are normalised rather than buffered.
        let this = self.clone();
        self.stream_done.replace(Some(rt::spawn(async move { this.run_stream().await })));

        let this = self.clone();
        // An expired deadline kills the child rather than leaving the thread `starting` forever (§3.1).
        let deadline = DeadlineOptions::new("claude/handshake", AGENT_HOST_DEADLINES.handshake_ms).on_timeout(move || this.close_query());
        match with_deadline(query.initialization_result(), deadline).await {
            // The commands THIS session loaded (its own settings sources, plugins and skills): an Agent Profile chat's composer offers these,
            // never the probe's Global list.
            Ok(init) => {
                self.init_commands.replace(Some(parse_initialization_commands(init.get("commands"))));
            }
            Err(error) => {
                self.teardown(ClaudeTeardownInput {
                    reason: format!("Claude did not finish starting: {}", error.message()),
                    status: ProviderSessionStatus::Error,
                    exit_kind: RuntimeSessionExitKind::Error,
                    recoverable: true,
                    turn_state: None,
                    turn_error: None,
                    emit_exit: None,
                })
                .await;
                return Err(error);
            }
        }

        self.update_record(|record| record.status = ProviderSessionStatus::Ready);
        self.current_cursor();
        self.emit(self.normalizer.session_state_changed(RuntimeSessionState::Ready, Some("session:started"), None));
        self.reconcile_goal_on_start();
        // The meter's denominator used to arrive only with the FIRST `result` (`modelUsage[*].contextWindow`), so the opening turn of every
        // session showed a bare token count and no percentage. Asking the CLI once the handshake is done fixes that, and it is never awaited:
        // readiness must not wait on a display refresh.
        self.refresh_context_usage(None);
        Ok(self.session())
    }

    /// Clear the `stoppedByUser` marks of `session_id`'s subagents (`stopped_subagents.rs`); answers what had to be left as it was, each logged
    /// here and shown in the chat by the caller.
    async fn clear_stop_markers(&self, session_id: &str) -> Vec<SubagentMarkerProblem> {
        let options = &self.options;
        let result = clear_subagent_stop_markers(&LocateClaudeTranscriptInput {
            config_dir: claude_config_dir(&options.env),
            cwd: options.cwd.clone(),
            session_id: session_id.to_owned(),
        })
        .await;
        let logger = &options.context.logger;
        if !result.cleared.is_empty() {
            let message = format!("claude: cleared the stop mark of {} subagent(s) before resuming {session_id}", result.cleared.len());
            logger.info(&message, Some(json!({ "threadId": self.thread_id, "files": result.cleared }).into()));
        }
        for problem in &result.problems {
            let message = format!("claude: could not clear a subagent's stop mark in {}", problem.path);
            logger.warn(&message, Some(json!({ "threadId": self.thread_id, "reason": problem.reason }).into()));
        }
        result.problems
    }

    /// Ask the CLI for its own `/context` accounting and fold the answer into the meter (§7.6), in the background.
    ///
    /// Deliberately best-effort in every direction: an older CLI rejects the control request, an SDK that predates it has no method at all, and a
    /// busy one may not answer inside the deadline. None of those is a turn failure and none of them earns a `runtime.warning` row: the meter
    /// simply keeps the last reading the stream produced. One debug line per session says so, so a host that never gets an answer is diagnosable
    /// without being noisy.
    pub(super) fn refresh_context_usage(self: &Rc<Self>, turn_id: Option<String>) {
        let query = self.query.borrow().clone();
        let Some(query) = query.filter(|_| !self.closed.get()) else { return };
        let this = self.clone();
        rt::spawn(async move {
            let deadline = DeadlineOptions::new("claude/context-usage", CLAUDE_CONTEXT_USAGE_DEADLINE_MS);
            match with_deadline(query.get_context_usage(Some("summary")), deadline).await {
                Ok(_) if this.closed.get() => {}
                Ok(response) => this.emit(this.normalizer.apply_context_usage(&response, turn_id.as_deref())),
                Err(error) => {
                    if !this.context_usage_unavailable_logged.replace(true) {
                        this.options.context.logger.debug(
                            "claude: the context-usage control request is unavailable on this CLI",
                            Some(json!({ "threadId": this.thread_id, "error": error.message() }).into()),
                        );
                    }
                }
            }
        })
        .detach();
    }

    /// Where the CLI's stderr goes: nowhere once the session is gone.
    fn stderr_sink(&self) -> OnStderr {
        let me = self.me.clone();
        Rc::new(move |data| {
            if let Some(session) = me.upgrade() {
                session.on_stderr(data);
            }
        })
    }

    fn on_stderr(&self, data: &str) {
        for line in self.stderr.push(data) {
            let event = match line.class {
                StderrLineClass::Drop => continue,
                StderrLineClass::Error => self.normalizer.error(&line.text, RuntimeErrorClass::ProviderError, None, None),
                StderrLineClass::Warning => self.normalizer.warning(&line.text, None, None),
            };
            self.emit(vec![event]);
        }
    }
}
