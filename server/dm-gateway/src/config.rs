use anyhow::{Context, Result, bail};
use std::{
    env,
    net::SocketAddr,
};

pub struct ServeConfig {
    pub tunnel_listen: SocketAddr,
    pub master_url: String,
    /// The shared secret presented to dm-master on `/gateway/*`.
    pub master_token: String,
}

pub fn parse_args() -> Result<Option<ServeConfig>> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        return Ok(None);
    }
    if args.first().is_some_and(|arg| arg == "serve") {
        args.remove(0);
    } else if args.first().is_some_and(|arg| arg == "host") {
        bail!(
            "the host command is no longer supported; host integration is provided by the Minecraft client"
        )
    } else if args.first().is_some_and(|arg| !arg.starts_with('-')) {
        bail!("unknown command '{}' (use --help for usage)", args[0])
    }
    parse_serve(&mut args.into_iter())
}

fn parse_serve(args: &mut impl Iterator<Item = String>) -> Result<Option<ServeConfig>> {
    let mut tunnel_listen = "0.0.0.0:25566".parse().unwrap();
    let mut master_url = "http://127.0.0.1:15566".to_string();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(None),
            "--tunnel-listen" => {
                tunnel_listen = args
                    .next()
                    .context("--tunnel-listen requires an address")?
                    .parse()
                    .context("invalid tunnel listen address")?
            }
            "--master" => {
                master_url = args.next().context("--master requires an HTTP URL")?;
                if !master_url.starts_with("http://") && !master_url.starts_with("https://") {
                    bail!("--master must be an HTTP or HTTPS URL");
                }
                while master_url.ends_with('/') {
                    master_url.pop();
                }
                if master_url.is_empty() {
                    bail!("--master must not be empty");
                }
            }
            other => bail!("unknown serve option '{other}' (use --help for usage)"),
        }
    }
    // Kept out of the arguments so it never shows in the process list.
    let master_token = env::var("DM_GATEWAY_TOKEN")
        .ok()
        .filter(|token| !token.is_empty())
        .context("no master credential: set DM_GATEWAY_TOKEN")?;
    Ok(Some(ServeConfig {
        tunnel_listen,
        master_url,
        master_token,
    }))
}

pub fn print_usage() {
    println!(
        "dm-gateway\n\nUsage:\n  dm-gateway [--master URL] [--tunnel-listen ADDR]\n  dm-gateway serve [--master URL] [--tunnel-listen ADDR]\n\nDefaults: --master http://127.0.0.1:15566 --tunnel-listen 0.0.0.0:25566\n\nRequired environment:\n  DM_GATEWAY_TOKEN  shared secret presented to dm-master\n\nHost integration is provided by the Minecraft client."
    );
}
