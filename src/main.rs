//! FuriOS AI session-bus daemon.

pub mod adapters;
mod configs;
pub mod core;
pub mod engine;
mod utils;

#[cfg(test)]
mod tests;

fn main() -> std::process::ExitCode {
    use adapters::logging::{ErrorReport, TracedError};
    use engine::ports::provider::ConnectionError;
    use std::process::ExitCode;

    let agent = match adapters::dbus::Agent::try_new(|client, account, model| {
        Box::pin(async move {
            account
                .ok_or(ConnectionError::NoSelection)?
                .connect(client, model)
                .await
        })
    }) {
        Ok(agent) => agent,
        Err(error) => {
            ErrorReport::log("startup", "could not initialize HTTP client", &error);
            return ExitCode::FAILURE;
        }
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            ErrorReport::log(
                "startup",
                "could not start Tokio",
                &TracedError::capture(error),
            );
            eprintln!("agentd: could not start Tokio");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(agent.serve()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            ErrorReport::log("service", "session bus service failed", &error);
            eprintln!("agentd: session bus service failed");
            ExitCode::FAILURE
        }
    }
}
