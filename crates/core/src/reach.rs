//! How to reach a Postgres server that this Mac can't connect to directly. Pure: the
//! `db` crate runs the commands made here.

use serde::{Deserialize, Serialize};

/// What to go through.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "through", rename_all = "lowercase")]
pub enum Reach {
    /// The system `ssh`, so `~/.ssh/config`, the agent, jump hosts and known hosts all
    /// apply. Host and port are as that server sees them.
    Ssh {
        /// A name from the SSH config, `user@host` or `user@host:port`.
        server: String,
    },
    /// `kubectl port-forward`. The port is the pod's or service's, the host unused.
    Kubernetes {
        /// `svc/postgres`, `deployment/postgres`, `pod/postgres-0`.
        resource: String,
        /// Empty: the context's own.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        namespace: String,
        /// Empty: kubectl's current one.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        context: String,
    },
}

/// These become arguments: a leading dash would make one an option.
fn arg(what: &str, value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("{what} is missing"));
    }
    if value.starts_with('-') || value.chars().any(char::is_control) {
        return Err(format!("{what} {value:?} can't be right"));
    }
    Ok(quote(value))
}

/// `server` and, from `server:2222`, the option for its port.
fn server_and_port(server: &str) -> (&str, String) {
    match server.trim().rsplit_once(':') {
        // Not the colons of a bare IPv6 address.
        Some((s, p)) if !s.contains(':') && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (s, format!("-p {p} ")),
        _ => (server.trim(), String::new()),
    }
}

/// The command that logs in at `server` and lets [`ssh_script`] go over that login, through
/// the socket it makes at `socket` once it is in. The folder that is in goes with it.
pub fn ssh_login(server: &str, socket: &str) -> Result<String, String> {
    let (server, at) = server_and_port(server);
    let folder = socket.rsplit_once('/').map_or(".", |(folder, _)| folder);
    Ok(format!(
        "trap : TERM; ssh -N -T -C -M -S {} -o ControlPersist=no -o ClearAllForwardings=yes -o RemoteCommand=none -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -o ConnectTimeout=15 {at}-- {} & wait $!; rm -rf {}",
        quote(&socket.replace('%', "%%")),
        arg("The SSH server", server)?,
        quote(folder),
    ))
}

/// The command that runs `script` on `server` with `sh`, whatever shell the user has
/// there, with `argument` as its `$1`. Goes over the login at `socket`, or logs in itself
/// if that is gone. Its output comes back compressed. `script`: no line breaks,
/// backslashes or `!`, which some shells read even inside quotes.
pub fn ssh_script(server: &str, socket: &str, script: &str, argument: &str) -> Result<String, String> {
    let (server, at) = server_and_port(server);
    let remote = format!("exec /bin/sh -c {} sh {}", quote(script), quote(argument));
    Ok(format!(
        "exec ssh -T -C -S {} -o ControlMaster=no -o ClearAllForwardings=yes -o RemoteCommand=none -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -o ConnectTimeout=15 {at}-- {} {}",
        quote(&socket.replace('%', "%%")),
        arg("The SSH server", server)?,
        quote(&remote),
    ))
}

impl Reach {
    /// The command that makes `host:port` answer on `127.0.0.1:local`, for `sh`.
    /// `Err`: what is missing or can't be right.
    pub fn command(&self, host: &str, port: u16, local: u16) -> Result<String, String> {
        match self {
            Reach::Ssh { server } => {
                let (server, at) = server_and_port(server);
                let host = if host.contains(':') { format!("[{host}]") } else { host.to_owned() };
                Ok(format!(
                    // A connection of our own, not one shared through ControlMaster. Asks
                    // the server for a sign of life, and gives up when it stays silent, so
                    // a dead tunnel is noticed.
                    "exec ssh -N -T -S none -o ControlMaster=no -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -o ConnectTimeout=15 {at}-L {} -- {}",
                    quote(&format!("127.0.0.1:{local}:{host}:{port}")),
                    arg("The SSH server", server)?,
                ))
            }
            Reach::Kubernetes { resource, namespace, context } => {
                let mut cmd = "exec kubectl port-forward --address=127.0.0.1".to_owned();
                for (flag, what, value) in [("--context=", "The context", context), ("--namespace=", "The namespace", namespace)] {
                    if !value.trim().is_empty() {
                        cmd.push_str(&format!(" {flag}{}", arg(what, value)?));
                    }
                }
                Ok(format!("{cmd} -- {} {local}:{port}", arg("The service or pod", resource)?))
            }
        }
    }

    /// The program it runs, for messages.
    pub fn program(&self) -> &'static str {
        match self {
            Reach::Ssh { .. } => "ssh",
            Reach::Kubernetes { .. } => "kubectl",
        }
    }

    /// A connection script that is one plain `ssh -L` or `kubectl port-forward` on
    /// `{port}`, as what it says, with the host and port it leads to. `None` for
    /// anything with a word in it that isn't understood: that stays a script.
    pub fn from_script(script: &str) -> Option<(Reach, String, u16)> {
        let script = script.trim();
        // Quotes, variables, pipes, several commands: the shell's business.
        if script.contains(['\n', '\'', '"', '$', '`', '|', ';', '&', '<', '>', '(', ')', '*', '\\', '#', '~']) {
            return None;
        }
        let mut words = script.split_whitespace().peekable();
        words.next_if_eq(&"exec");
        match words.next()? {
            "kubectl" => {
                let (mut namespace, mut context, mut plain) = (String::new(), String::new(), Vec::new());
                while let Some(w) = words.next() {
                    let (flag, value) = w.split_once('=').map_or((w, None), |(f, v)| (f, Some(v)));
                    match flag {
                        "-n" | "--namespace" => namespace = value.or_else(|| words.next())?.into(),
                        "--context" => context = value.or_else(|| words.next())?.into(),
                        "--address" if matches!(value.or_else(|| words.next())?, "127.0.0.1" | "localhost") => {}
                        _ if w.starts_with('-') => return None,
                        _ => plain.push(w),
                    }
                }
                let ["port-forward", resource, ports] = plain[..] else { return None };
                let port = ports.strip_prefix("{port}:")?.parse().ok()?;
                Some((Reach::Kubernetes { resource: resource.into(), namespace, context }, "localhost".into(), port))
            }
            "ssh" => {
                let (mut forward, mut at, mut server) = (None, None, None);
                while let Some(w) = words.next() {
                    match w {
                        "-N" | "-T" | "-NT" | "-TN" => {}
                        "-L" | "-NL" => forward = Some(words.next()?),
                        "-p" => at = Some(words.next()?.parse::<u16>().ok()?),
                        _ if w.starts_with('-') || server.is_some() => return None,
                        _ => server = Some(w),
                    }
                }
                let to = forward?;
                let to = to.strip_prefix("{port}:").or_else(|| to.strip_prefix("127.0.0.1:{port}:")).or_else(|| to.strip_prefix("localhost:{port}:"))?;
                let (host, port) = to.rsplit_once(':')?;
                let server = match at {
                    Some(p) => format!("{}:{p}", server?),
                    None => server?.to_owned(),
                };
                Some((Reach::Ssh { server }, host.trim_matches(['[', ']']).into(), port.parse().ok()?))
            }
            _ => None,
        }
    }
}

/// One word for `sh`, whatever is in it.
fn quote(s: &str) -> String {
    if s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:@%+=,".contains(&b)) { s.to_owned() } else { format!("'{}'", s.replace('\'', r"'\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kube(resource: &str, namespace: &str, context: &str) -> Reach {
        Reach::Kubernetes { resource: resource.into(), namespace: namespace.into(), context: context.into() }
    }
    fn ssh(server: &str) -> Reach {
        Reach::Ssh { server: server.into() }
    }

    #[test]
    fn commands_for_ssh_and_kubectl() {
        let c = ssh("bastion").command("db.internal", 5432, 6000).unwrap();
        assert!(c.starts_with("exec ssh -N -T ") && c.ends_with(" -L 127.0.0.1:6000:db.internal:5432 -- bastion"), "{c}");
        assert!(ssh("me@host:2222").command("localhost", 5432, 6000).unwrap().ends_with(" -p 2222 -L 127.0.0.1:6000:localhost:5432 -- me@host"));
        assert!(ssh("fe80::1").command("::1", 5432, 6000).unwrap().ends_with(" -L '127.0.0.1:6000:[::1]:5432' -- fe80::1"));
        assert_eq!(kube("svc/pg", "", "").command("x", 5432, 6000).unwrap(), "exec kubectl port-forward --address=127.0.0.1 -- svc/pg 6000:5432");
        assert_eq!(
            kube("svc/pg", "data", "prod cluster").command("x", 5432, 6000).unwrap(),
            "exec kubectl port-forward --address=127.0.0.1 --context='prod cluster' --namespace=data -- svc/pg 6000:5432"
        );
    }

    #[test]
    fn what_is_typed_stays_one_argument() {
        assert!(ssh("a; rm -rf x").command("h", 1, 2).unwrap().ends_with("-- 'a; rm -rf x'"));
        assert!(ssh("it's").command("h$(x)", 1, 2).unwrap().ends_with(r"-L '127.0.0.1:2:h$(x):1' -- 'it'\''s'"));
        assert!(ssh("-oProxyCommand=x").command("h", 1, 2).is_err());
        assert!(kube("--kubeconfig=x", "", "").command("h", 1, 2).is_err());
        assert_eq!(ssh(" ").command("h", 1, 2), Err("The SSH server is missing".into()));
    }

    #[test]
    fn plain_scripts_become_settings_and_others_stay() {
        assert_eq!(Reach::from_script("kubectl port-forward svc/postgres {port}:5432"), Some((kube("svc/postgres", "", ""), "localhost".into(), 5432)));
        assert_eq!(
            Reach::from_script("exec kubectl --context prod -n data port-forward pod/pg-0 {port}:6432\n"),
            Some((kube("pod/pg-0", "data", "prod"), "localhost".into(), 6432))
        );
        assert_eq!(Reach::from_script("ssh -N -L {port}:db.internal:5432 me@bastion"), Some((ssh("me@bastion"), "db.internal".into(), 5432)));
        assert_eq!(Reach::from_script("ssh -p 2222 -NL 127.0.0.1:{port}:localhost:5432 b"), Some((ssh("b:2222"), "localhost".into(), 5432)));
        for script in [
            "kubectl port-forward svc/pg 5432:5432",
            "aws sso login && kubectl port-forward svc/pg {port}:5432",
            "kubectl --kubeconfig x port-forward svc/pg {port}:5432",
            "ssh -N -i key -L {port}:db:5432 b",
            "ssh -N b",
            "kubectl port-forward svc/$PG {port}:5432",
            "kubectl login\nkubectl port-forward svc/pg {port}:5432",
            "cloud-sql-proxy --port {port} x",
            "",
        ] {
            assert_eq!(Reach::from_script(script), None, "{script}");
        }
    }

    #[test]
    fn saved_as_readable_toml() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct T {
            reach: Reach,
        }
        let text = toml::to_string(&T { reach: kube("svc/pg", "", "") }).unwrap();
        assert_eq!(text, "[reach]\nthrough = \"kubernetes\"\nresource = \"svc/pg\"\n");
        assert_eq!(toml::from_str::<T>(&text).unwrap().reach, kube("svc/pg", "", ""));
    }
}
