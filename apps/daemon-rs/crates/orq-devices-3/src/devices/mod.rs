//! The device service: leases, the action log, port forwards, screenshots and thumbnails (`apps/daemon/src/devices`).
pub mod action_log;
pub mod forwards;
pub mod machine_access;
pub mod screenshots;
pub mod service;
pub mod testing;
pub mod thumbnails;
pub mod user_actions;

// Tests of modules in orq-devices-1 and orq-devices-2 that run over this crate's test doubles.
#[cfg(test)]
mod actions_test;
#[cfg(test)]
mod agent_device_test;
#[cfg(test)]
mod host_test;
#[cfg(test)]
mod image_pool_test;
#[cfg(test)]
mod pool_actor_test;
#[cfg(test)]
mod test_support;
