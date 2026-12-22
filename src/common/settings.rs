//! `ncmd settings`: the switches that change how ncmd behaves, in one place. ncmd's own live in
//! settings.json next to the saved logins; the others show and set what already has a home (agent
//! autostart, default PC, default shell).

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::util::OnOff;

/// Unknown fields survive (an older ncmd must not drop a newer one's settings).
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct File {
    auto_elevate: bool,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

fn path() -> Result<std::path::PathBuf> {
    Ok(ncmd_client::config_dir()?.join("settings.json"))
}

fn load() -> Result<File> {
    let p = path()?;
    match std::fs::read_to_string(&p) {
        Ok(s) => serde_json::from_str(&s).with_context(|| format!("{} is damaged — fix or delete it", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

fn save(f: &File) -> Result<()> {
    let p = path()?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    // written aside and renamed: a crash never leaves half a file
    let tmp = p.with_extension("json.new");
    std::fs::write(&tmp, serde_json::to_string_pretty(f)?)?;
    std::fs::rename(&tmp, &p).with_context(|| format!("write {}", p.display()))
}

pub fn auto_elevate() -> bool {
    load().is_ok_and(|f| f.auto_elevate)
}

struct Setting {
    name: &'static str,
    about: &'static str,
    get: fn() -> Result<String>,
    set: fn(&str) -> Result<()>,
}

fn on_off(b: bool) -> String {
    if b { "on" } else { "off" }.into()
}

fn parse_on_off(v: &str) -> Result<bool> {
    <OnOff as clap::ValueEnum>::from_str(v, true).map(|o| o == OnOff::On).map_err(|_| anyhow::anyhow!("use on or off, not '{v}'"))
}

fn settings() -> Vec<Setting> {
    let mut v = vec![
        Setting {
            name: "auto-elevate",
            about: if cfg!(windows) { "commands that need admin rights get them by themselves (through `ncmd admin`)" } else { "commands that need root are run again with sudo" },
            get: || Ok(on_off(load()?.auto_elevate)),
            set: |v| {
                let mut f = load()?;
                f.auto_elevate = parse_on_off(v)?;
                save(&f)?;
                #[cfg(windows)]
                if f.auto_elevate && !(crate::agent::service::allow_admin() && crate::agent::service::reachable()) {
                    println!("note: this works through `ncmd admin`, which isn't set up yet — once, from an elevated terminal: ncmd agent service on --allow-admin");
                }
                Ok(())
            },
        },
        Setting {
            name: "agent-autostart",
            about: "start the desktop agent when you sign in",
            #[cfg(windows)]
            get: || Ok(on_off(crate::install::autostart())),
            #[cfg(unix)]
            get: || Ok(on_off(crate::agent::autostart())),
            #[cfg(windows)]
            set: |v| crate::install::set_autostart(parse_on_off(v)?),
            #[cfg(unix)]
            set: |v| crate::agent::set_autostart(parse_on_off(v)?),
        },
        Setting {
            name: "default-pc",
            about: "the PC `ncmd run …` controls",
            get: || Ok(ncmd_client::find_host(None).map_or("(none)".into(), |h| h.name)),
            set: |v| ncmd_client::cmd_default(v.trim_start_matches('@')).map(|_| ()),
        },
    ];
    if cfg!(windows) {
        v.push(Setting {
            name: "shell",
            about: "what `ncmd shell` and `ncmd root` use: pwsh, powershell, cmd or a program's path",
            #[cfg(windows)]
            get: || Ok(crate::winshell::default_label()),
            #[cfg(windows)]
            set: |v| crate::winshell::set_default(v).map(|_| ()),
            #[cfg(unix)]
            get: || Ok(String::new()),
            #[cfg(unix)]
            set: |_| Ok(()),
        });
    }
    v
}

/// `ncmd settings [name] [value]`
pub fn run(name: Option<&str>, value: Option<&str>, json: bool) -> Result<()> {
    let all = settings();
    let Some(name) = name else {
        if json {
            let m: serde_json::Map<String, serde_json::Value> = all.iter().map(|s| (s.name.to_string(), (s.get)().unwrap_or_default().into())).collect();
            crate::util::print_json(&m);
            return Ok(());
        }
        for s in &all {
            println!("{:<16} {:<12} {}", s.name, (s.get)().unwrap_or_else(|e| format!("({e:#})")), s.about);
        }
        println!("\nchange one: ncmd settings <name> <value>");
        return Ok(());
    };
    let Some(s) = all.iter().find(|s| s.name.eq_ignore_ascii_case(name)) else {
        bail!("no setting '{name}' — there are: {}", all.iter().map(|s| s.name).collect::<Vec<_>>().join(", "));
    };
    if let Some(v) = value {
        (s.set)(v)?;
    }
    let now = (s.get)()?;
    if json {
        crate::util::print_json(&serde_json::json!({ s.name: now }));
    } else {
        println!("{}: {now}", s.name);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::File;

    #[test]
    fn keeps_unknown_settings() {
        let f: File = serde_json::from_str(r#"{"auto_elevate":true,"from_the_future":5}"#).unwrap();
        assert!(f.auto_elevate && serde_json::to_string(&f).unwrap().contains("from_the_future"));
        assert!(!serde_json::from_str::<File>("{}").unwrap().auto_elevate);
    }
}
