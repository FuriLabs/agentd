mod access;
mod lookup;
mod request;

use std::{
    io::{self, Write},
    process::ExitCode,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn run() -> io::Result<()> {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().map_err(|_| io::ErrorKind::InvalidInput))
        .collect::<Result<Vec<_>, _>>()?;
    let request = request::DiscoveryRequest::parse(&args).ok_or(io::ErrorKind::InvalidInput)?;
    access::check_execute_access_support()?;
    io::stdout().write_all(&request.encoded_results())
}
