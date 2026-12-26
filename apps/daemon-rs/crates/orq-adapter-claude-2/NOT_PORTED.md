# Tests of this unit that are not in this crate

- `skills.test.ts`: only its two AskUserQuestion suites test a module of this crate (`questions.ts`); they are in
  `src/agent_host/adapters/claude/skills_questions_test.rs`. The other suites test `skills.ts` and `skill-dispatch.ts` and are ported in
  `orq-adapter-claude-1` (`src/agent_host/adapters/claude/skills_test.rs`). Nothing is skipped.
