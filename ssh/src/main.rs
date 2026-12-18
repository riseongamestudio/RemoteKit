use remotekit_ssh::{Config, Result};
use std::{collections::HashSet, path::PathBuf};

const HELP: &str = "remotekit-ssh <client|server> --namespace APP --key-file FILE
  --local-ip IPV4 --peer-ip IPV4  Direct bind and pinned peer hint
  --quic-port PORT                Direct host UDP port (default 42223)
  --listen LOOPBACK:PORT           Client TCP listener (default 127.0.0.1:42222)
  --target LOOPBACK:PORT           Host SSH service (default 127.0.0.1:22)
  --allow-community-relay          Explicitly enable public relay/discovery fallback
  --auto                            Use paired-identity discovery; no LAN addresses
  --relay-only                     Disable direct (requires relay opt-in)

Use an independent namespace + random private pairing file for each app/pair.
Keep normal OpenSSH host-key verification and SSH user authentication enabled.
No SSH command is automatically retried. Ctrl-C closes this process's sessions.";

struct Arguments {
    config: Config,
    namespace: String,
    key_file: PathBuf,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Option<Arguments>> {
    let mut args = args.into_iter();
    let Some(role) = args.next() else {
        return Err(HELP.into());
    };
    if role == "--help" || role == "-h" {
        return Ok(None);
    }
    let mut config = Config {
        server: match role.as_str() {
            "client" => false,
            "server" => true,
            _ => return Err("expected client or server; use --help".into()),
        },
        ..Config::default()
    };
    let mut namespace = None;
    let mut key_file = None;
    let mut seen = HashSet::new();
    while let Some(flag) = args.next() {
        if !seen.insert(flag.clone()) {
            return Err("duplicate option".into());
        }
        match flag.as_str() {
            "--allow-community-relay" => config.allow_community_relay = true,
            "--auto" => {
                config.auto = true;
                config.allow_community_relay = true;
            }
            "--relay-only" => config.relay_only = true,
            "--help" | "-h" => return Ok(None),
            _ => {
                // Reject unknown flags before consuming a value; errors never echo secrets.
                if !matches!(
                    flag.as_str(),
                    "--namespace"
                        | "--key-file"
                        | "--local-ip"
                        | "--peer-ip"
                        | "--auto"
                        | "--quic-port"
                        | "--listen"
                        | "--target"
                ) {
                    return Err("unknown option; use --help".into());
                }
                let value = args.next().ok_or("missing option value")?;
                match flag.as_str() {
                    "--namespace" => namespace = Some(value),
                    "--key-file" => key_file = Some(PathBuf::from(value)),
                    "--local-ip" => {
                        config.local_ip = value.parse().map_err(|_| "invalid local IPv4")?
                    }
                    "--peer-ip" => {
                        config.peer_ip = value.parse().map_err(|_| "invalid peer IPv4")?
                    }
                    "--quic-port" => {
                        config.quic_port = value.parse().map_err(|_| "invalid UDP port")?
                    }
                    "--listen" => {
                        config.listen = value.parse().map_err(|_| "invalid TCP listener")?
                    }
                    "--target" => {
                        config.target = value.parse().map_err(|_| "invalid SSH target")?
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
    config.validate()?;
    Ok(Some(Arguments {
        config,
        namespace: namespace.ok_or("--namespace is required")?,
        key_file: key_file.ok_or("--key-file is required")?,
    }))
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let Some(args) = parse(std::env::args().skip(1))? else {
        println!("{HELP}");
        return Ok(());
    };
    // A path, never the pairing secret itself, is passed on the command line.
    let code =
        std::fs::read_to_string(args.key_file).map_err(|_| "cannot read private pairing file")?;
    let key = peerlink::PairKey::new(&args.namespace, code.trim())?;
    tokio::select! {
        result = remotekit_ssh::run(key, args.config) => result,
        result = tokio::signal::ctrl_c() => { result?; Ok(()) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn input(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }
    #[test]
    fn parser_is_offline_explicit_and_rejects_ambiguous_or_public_tcp_options() {
        assert!(parse(input("--help")).unwrap().is_none());
        let args = parse(input("client --namespace org.example.ssh --key-file local/pair.key --local-ip 192.0.2.10 --peer-ip 192.0.2.11")).unwrap().unwrap();
        assert!(!args.config.allow_community_relay);
        let auto = parse(input(
            "client --auto --namespace org.example.ssh --key-file local/pair.key",
        ))
        .unwrap()
        .unwrap();
        assert!(auto.config.auto);
        assert!(auto.config.allow_community_relay);
        assert!(
            parse(input(
                "client --relay-only --namespace org.example.ssh --key-file local/pair.key"
            ))
            .is_err()
        );
        assert!(parse(input("client --relay-only --allow-community-relay --namespace org.example.ssh --key-file local/pair.key --listen 0.0.0.0:2222")).is_err());
        assert!(parse(input("client --relay-only --allow-community-relay --namespace org.example.ssh --key-file local/pair.key --target 192.0.2.1:22")).is_err());
        assert!(parse(input("client --relay-only --allow-community-relay --namespace org.example.ssh --key-file local/pair.key --quic-port 0")).is_err());
        assert!(parse(input("client --relay-only --allow-community-relay --namespace org.example.ssh --key-file local/pair.key --key-file duplicate")).is_err());
        assert!(parse(input("client --relay-only --allow-community-relay --namespace org.example.ssh --key-file local/pair.key --unknown x")).is_err());
    }
}
