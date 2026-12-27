pub mod cooldowns;
pub mod failover;
pub mod families;
pub mod prompt;
pub mod select;
/// The fakes of the agent block's tests, used by other crates' tests too.
pub mod testing {
    pub mod fake_chat_host;
    pub mod fake_clock;
}
