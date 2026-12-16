//! The Linux implementation: what ncmd does on a Linux PC.
pub mod setup;

use anyhow::{Result, bail};

use crate::cli::args::*;

/// A command that only exists on Windows: say how to run it on a Windows PC instead of "not found".
fn windows_only(name: &str, args: &[String]) -> anyhow::Error {
    let rest = args.iter().skip_while(|a| a.starts_with('-')).cloned().collect::<Vec<_>>().join(" ");
    anyhow::anyhow!("`{name}` is a Windows command — to use it on a Windows PC: ncmd @<pc> {rest}")
}

pub fn dispatch(cmd: Cmd, _json: bool, args: &[String]) -> Result<i32> {
    match cmd {
        Cmd::Help { topic } => crate::help::help(&topic),
        Cmd::Discover => return ncmd_client::cmd_discover(),
        Cmd::Login { target, key, password } => {
            let cred = match (key, password) {
                (Some(k), _) => ncmd_client::Cred::Key(k),
                (None, Some(p)) => ncmd_client::Cred::Password(p),
                (None, None) => ncmd_client::Cred::Ask,
            };
            return ncmd_client::cmd_login(&target, cred);
        }
        Cmd::Logout { target } => return ncmd_client::cmd_logout(&target),
        Cmd::Hosts => return ncmd_client::cmd_hosts(),
        Cmd::Default { target: Some(t) } => return ncmd_client::cmd_default(&t),
        Cmd::Default { target: None } => return ncmd_client::cmd_hosts(),
        Cmd::Root { target } => return ncmd_client::root(target.as_deref()),
        Cmd::Run { .. } => bail!("`ncmd run` is handled before parsing"),
        Cmd::Install { system, .. } => return setup::install(system),
        Cmd::Update { check, force } => return setup::update(check, force),
        Cmd::Uninstall { purge, .. } => return setup::uninstall(purge),
        Cmd::Wait { ms } => crate::util::sleep_ms(ms),
        Cmd::Reg(_) => return Err(windows_only("reg", args)),
        Cmd::Refresh { .. } => return Err(windows_only("refresh", args)),
        _ => bail!(
            "`{}` isn't ported to Linux yet (0.7 is in progress) — on a Windows PC: ncmd @<pc> {}",
            args.first().map_or("", |s| s.as_str()),
            args.join(" ")
        ),
    }
    Ok(0)
}
