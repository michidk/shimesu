//! Implementations of the CLI subcommands.
//!
//! Commands are written against two provider-neutral boundaries: `ControlPlane` (provisioning
//! and health) and `DataPlane` (site files, site records, edge caches). AWS and Cloudflare each
//! implement both.

mod aws_error;
mod cloudflare;
mod content_store;
mod control_plane;
mod data_plane;
pub mod doctor;
pub mod publish;
pub mod site;
pub mod skill;
pub mod stack;
pub mod status;
mod support;

pub use control_plane::{
    run_doctor, run_stack_destroy, run_stack_init, run_stack_teardown, run_stack_update, run_status,
};
pub use publish::{run_publish, PublishRequest};
pub use site::{run_delete, run_inspect, run_list};
pub use skill::{run_skill_install, run_skill_show};
pub use stack::{StackDestroyInput, StackInitInput, StackTeardownInput};
