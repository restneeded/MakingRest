//! The RestMemory server. It is configured with environment variables only, so that no secret is
//! in its arguments, and no message repeats the value of one.

use makingrest_restmemory::server::{Service, serve};
use makingrest_restmemory::{BackendError, Limits, PostgresBackend, SnapshotSigner, TokenHashKey};
use postgres::{Config, NoTls};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "usage: makingrest-restmemory-server serve | migrate | healthcheck

  serve        answers requests; the database has to be up to date
  migrate      brings the database up to date, as the owner of its tables
  healthcheck  asks a running server whether it works

RESTMEMORY_DATABASE_URL        postgres:// URL (serve, migrate)
RESTMEMORY_TOKEN_HASH_KEY      secret key of token hashes, 64 lowercase hex characters (serve)
RESTMEMORY_MASTER_SIGNING_KEY  secret Ed25519 seed, 64 lowercase hex characters (serve)
RESTMEMORY_ADMIN_PASSWORD      turns on the web pages at /portal on the listener for
                               administrators, which ask for it (serve, optional)
RESTMEMORY_PUBLIC_BIND         address and port for everyone (default 127.0.0.1:8480)
RESTMEMORY_ADMIN_BIND          address and port for administrators (default 127.0.0.1:8481)
RESTMEMORY_MAX_BODY_BYTES      largest request body (default 81920), except for answers to
                               diagnostics requests, which may always have 614400 bytes";

const DATABASE_URL: &str = "RESTMEMORY_DATABASE_URL";
const SIGNING_KEY: &str = "RESTMEMORY_MASTER_SIGNING_KEY";
const TOKEN_KEY: &str = "RESTMEMORY_TOKEN_HASH_KEY";
const ADMIN_PASSWORD: &str = "RESTMEMORY_ADMIN_PASSWORD";
const PUBLIC_BIND: &str = "RESTMEMORY_PUBLIC_BIND";
const ADMIN_BIND: &str = "RESTMEMORY_ADMIN_BIND";
const MAX_BODY_BYTES: &str = "RESTMEMORY_MAX_BODY_BYTES";

/// What one installation may submit.
const LIMITS: Limits = Limits {
    per_minute: 30,
    // Presence heartbeats share replay protection with submissions; leave room for long runs.
    per_day: 10000,
};

fn main() -> ExitCode {
    // The message of a panic could have a part of a request.
    std::panic::set_hook(Box::new(|info| match info.location() {
        Some(at) => eprintln!("panic at {}:{}", at.file(), at.line()),
        None => eprintln!("panic"),
    }));
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let command = match &arguments[..] {
        [command] => command.to_str(),
        _ => None,
    };
    let result = match command {
        Some("serve") => run_server(),
        Some("migrate") => database().and_then(|config| migrate(&config)),
        Some("healthcheck") => healthcheck(),
        Some("--help" | "-h" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// `None` when the variable is not set or empty.
fn variable(name: &str) -> Result<Option<String>, String> {
    match std::env::var_os(name) {
        Some(value) if !value.is_empty() => {
            let value = value.into_string();
            Ok(Some(value.map_err(|_| format!("{name} is not text"))?))
        }
        _ => Ok(None),
    }
}

fn required(name: &str) -> Result<String, String> {
    variable(name)?.ok_or_else(|| format!("{name} is not set"))
}

fn address(name: &str, default: &str) -> Result<SocketAddr, String> {
    let text = variable(name)?.unwrap_or_else(|| default.into());
    let address = text.parse();
    address.map_err(|_| format!("{name} is not an IP address with a port"))
}

fn public_address() -> Result<SocketAddr, String> {
    address(PUBLIC_BIND, "127.0.0.1:8480")
}

fn max_body_bytes() -> Result<usize, String> {
    let Some(text) = variable(MAX_BODY_BYTES)? else {
        return Ok(80 * 1024);
    };
    let number = text.parse().ok();
    let number = number.filter(|number| (1024..=1024 * 1024).contains(number));
    number.ok_or_else(|| format!("{MAX_BODY_BYTES} is not a number from 1024 to 1048576"))
}

fn database() -> Result<Config, String> {
    let config = required(DATABASE_URL)?.parse::<Config>();
    // The reason could repeat a part of the URL.
    let mut config =
        config.map_err(|_| format!("{DATABASE_URL} is not a valid postgres:// URL"))?;
    if config.get_connect_timeout().is_none() {
        config.connect_timeout(Duration::from_secs(5));
    }
    Ok(config)
}

fn storage(error: BackendError) -> String {
    format!("the database cannot be used: {}", error.reason())
}

fn migrate(config: &Config) -> Result<(), String> {
    let client = config.connect(NoTls);
    let mut client = client.map_err(|error| storage(error.into()))?;
    PostgresBackend::migrate(&mut client)
        .map_err(|error| format!("the migration failed: {}", error.reason()))
}

fn listen(name: &str, address: SocketAddr) -> Result<tiny_http::Server, String> {
    let server = tiny_http::Server::http(address);
    server.map_err(|_| format!("{name}: cannot listen on {address}"))
}

fn run_server() -> Result<(), String> {
    let mut config = database()?;
    let token_key = TokenHashKey::from_hex(&required(TOKEN_KEY)?)
        .ok_or_else(|| format!("{TOKEN_KEY} is not 64 lowercase hex characters"))?;
    let signer = SnapshotSigner::from_hex_seed(&required(SIGNING_KEY)?)
        .ok_or_else(|| format!("{SIGNING_KEY} is not 64 lowercase hex characters"))?;
    let (public, admin) = (public_address()?, address(ADMIN_BIND, "127.0.0.1:8481")?);
    if public == admin && public.port() != 0 {
        return Err(format!("{PUBLIC_BIND} and {ADMIN_BIND} are the same"));
    }
    let max_body_bytes = max_body_bytes()?;
    let password = variable(ADMIN_PASSWORD)?;

    // All requests share the connection, so none may hold it for long.
    let options = config.get_options().unwrap_or_default();
    config.options(&format!("{options} -c statement_timeout=10s"));
    config.tcp_user_timeout(Duration::from_secs(10));
    let backend = PostgresBackend::connect(config).map_err(storage)?;
    let key = signer.public_key().0;
    let mut service = Service::new(Arc::new(backend), LIMITS, token_key, signer, max_body_bytes);
    if let Some(password) = password {
        service = service.with_portal(&password);
    }

    let (public, admin) = (listen(PUBLIC_BIND, public)?, listen(ADMIN_BIND, admin)?);
    println!("public listener: {}", public.server_addr());
    println!("admin listener: {}", admin.server_addr());
    let key: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
    println!("snapshot public key: {key}");
    let error = serve(service, public, admin);
    Err(format!("a listener failed: {}", error.kind()))
}

fn healthcheck() -> Result<(), String> {
    let mut address = public_address()?;
    if address.ip().is_unspecified() {
        address.set_ip(match address {
            SocketAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            SocketAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
        });
    }
    let ask = || {
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let request = "GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        stream.write_all(request.as_bytes())?;
        let mut status = [0; 13];
        stream.read_exact(&mut status)?;
        // So that the server can finish its response.
        std::io::copy(&mut stream.take(64 * 1024), &mut std::io::sink())?;
        Ok(status)
    };
    let status = ask().map_err(|error: std::io::Error| format!("no answer: {}", error.kind()))?;
    match &status == b"HTTP/1.1 200 " {
        true => Ok(()),
        false => Err("the server is not healthy".into()),
    }
}
