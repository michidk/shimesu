//! Provider-neutral control plane: provisioning, lifecycle, and health of an installation.
//!
//! Every provider implements the full `ControlPlane` surface; the public `run_*` functions pick
//! the implementation from the configured provider. Provider internals (CloudFormation stacks,
//! ACM, Route 53 on AWS; REST calls on Cloudflare) stay private to each implementation.

use crate::cli::Output;
use crate::commands::cloudflare::Cloudflare;
use crate::commands::stack::{StackDestroyInput, StackInitInput, StackTeardownInput};
use crate::commands::{doctor, stack, status};
use crate::config::{Config, Provider};
use crate::error::Result;

pub(crate) trait ControlPlane {
    async fn init(&self, config: &Config, output: &Output, input: StackInitInput<'_>)
        -> Result<()>;
    async fn update(&self, config: &Config, output: &Output) -> Result<()>;
    async fn destroy(
        &self,
        config: &Config,
        output: &Output,
        input: StackDestroyInput,
    ) -> Result<()>;
    async fn teardown(
        &self,
        config: &Config,
        output: &Output,
        input: StackTeardownInput,
    ) -> Result<()>;
    async fn status(&self, config: &Config, output: &Output) -> Result<()>;
    async fn doctor(&self, config: &Config, output: &Output) -> Result<()>;
}

/// CloudFormation-based installation (certificate stack in us-east-1 + regional stack).
pub(crate) struct Aws;

impl ControlPlane for Aws {
    async fn init(
        &self,
        config: &Config,
        output: &Output,
        input: StackInitInput<'_>,
    ) -> Result<()> {
        stack::run_stack_init(config, output, input).await
    }

    async fn update(&self, config: &Config, output: &Output) -> Result<()> {
        stack::run_stack_update(config, output).await
    }

    async fn destroy(
        &self,
        config: &Config,
        output: &Output,
        input: StackDestroyInput,
    ) -> Result<()> {
        stack::run_stack_destroy(config, output, input).await
    }

    async fn teardown(
        &self,
        config: &Config,
        output: &Output,
        input: StackTeardownInput,
    ) -> Result<()> {
        stack::run_stack_teardown(config, output, input).await
    }

    async fn status(&self, config: &Config, output: &Output) -> Result<()> {
        status::run_status(config, output).await
    }

    async fn doctor(&self, config: &Config, output: &Output) -> Result<()> {
        doctor::run_doctor(config, output).await
    }
}

/// Expands to `$plane.$method(args).await` for the configured provider.
macro_rules! dispatch {
    ($config:expr, $method:ident($($arg:expr),*)) => {
        match $config.provider {
            Provider::Aws => Aws.$method($config, $($arg),*).await,
            Provider::Cloudflare => Cloudflare.$method($config, $($arg),*).await,
        }
    };
}

pub async fn run_stack_init(
    config: &Config,
    output: &Output,
    input: StackInitInput<'_>,
) -> Result<()> {
    dispatch!(config, init(output, input))
}

pub async fn run_stack_update(config: &Config, output: &Output) -> Result<()> {
    dispatch!(config, update(output))
}

pub async fn run_stack_destroy(
    config: &Config,
    output: &Output,
    input: StackDestroyInput,
) -> Result<()> {
    dispatch!(config, destroy(output, input))
}

pub async fn run_stack_teardown(
    config: &Config,
    output: &Output,
    input: StackTeardownInput,
) -> Result<()> {
    dispatch!(config, teardown(output, input))
}

pub async fn run_status(config: &Config, output: &Output) -> Result<()> {
    dispatch!(config, status(output))
}

pub async fn run_doctor(config: &Config, output: &Output) -> Result<()> {
    dispatch!(config, doctor(output))
}
