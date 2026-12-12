//! `ncmd service …` — Windows services (replaces NirCmd `service`).

use anyhow::{Result, bail};
use serde::Serialize;
use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows::Win32::System::Services::*;
use windows::core::PCWSTR;

use crate::util::h;

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn friendly(e: windows::core::Error, what: &str) -> anyhow::Error {
    if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
        anyhow::anyhow!("{what}: access denied — controlling services needs an elevated (administrator) terminal")
    } else {
        anyhow::anyhow!("{what}: {}", e.message())
    }
}

#[derive(Serialize, Clone)]
pub struct SvcInfo {
    pub name: String,
    pub display_name: String,
    pub state: &'static str,
    pub pid: u32,
}

fn state_name(s: SERVICE_STATUS_CURRENT_STATE) -> &'static str {
    match s {
        SERVICE_STOPPED => "stopped",
        SERVICE_START_PENDING => "starting",
        SERVICE_STOP_PENDING => "stopping",
        SERVICE_RUNNING => "running",
        SERVICE_CONTINUE_PENDING => "continuing",
        SERVICE_PAUSE_PENDING => "pausing",
        SERVICE_PAUSED => "paused",
        _ => "unknown",
    }
}

fn manager(access: u32) -> Result<Sc> {
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access).map(Sc).map_err(|e| friendly(e, "open service manager")) }
}

pub fn list() -> Result<Vec<SvcInfo>> {
    let m = manager(SC_MANAGER_ENUMERATE_SERVICE)?;
    let mut out = Vec::new();
    unsafe {
        let mut need = 0u32;
        let mut count = 0u32;
        let mut resume = 0u32;
        let _ = EnumServicesStatusExW(m.0, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_STATE_ALL, None, &mut need, &mut count, Some(&mut resume), PCWSTR::null());
        let mut buf = vec![0u8; need as usize + 4096];
        resume = 0;
        EnumServicesStatusExW(m.0, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_STATE_ALL, Some(&mut buf), &mut need, &mut count, Some(&mut resume), PCWSTR::null())
            .map_err(|e| friendly(e, "list services"))?;
        let items = std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
        for s in items {
            out.push(SvcInfo {
                name: s.lpServiceName.to_string().unwrap_or_default(),
                display_name: s.lpDisplayName.to_string().unwrap_or_default(),
                state: state_name(s.ServiceStatusProcess.dwCurrentState),
                pid: s.ServiceStatusProcess.dwProcessId,
            });
        }
    }
    out.sort_by_key(|s| s.name.to_lowercase());
    Ok(out)
}

/// Service by exact name, then exact display name, then unique display-name substring.
fn resolve(query: &str) -> Result<SvcInfo> {
    let all = list()?;
    let q = query.to_lowercase();
    if let Some(s) = all.iter().find(|s| s.name.to_lowercase() == q || s.display_name.to_lowercase() == q) {
        return Ok(s.clone());
    }
    let hits: Vec<&SvcInfo> = all.iter().filter(|s| s.display_name.to_lowercase().contains(&q) || s.name.to_lowercase().contains(&q)).collect();
    match hits.len() {
        0 => bail!("no service matching '{query}' (see `ncmd service list`)"),
        1 => Ok(hits[0].clone()),
        n => bail!(
            "'{query}' matches {n} services: {} — be more specific",
            hits.iter().take(6).map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

fn open(name: &str, access: u32) -> Result<Sc> {
    let m = manager(SC_MANAGER_CONNECT)?;
    unsafe { OpenServiceW(m.0, &h(name), access).map(Sc).map_err(|e| friendly(e, &format!("service {name}"))) }
}

fn query(s: &Sc) -> Result<SERVICE_STATUS_PROCESS> {
    let mut st = SERVICE_STATUS_PROCESS::default();
    let mut need = 0u32;
    unsafe {
        let buf = std::slice::from_raw_parts_mut(&mut st as *mut _ as *mut u8, size_of::<SERVICE_STATUS_PROCESS>());
        QueryServiceStatusEx(s.0, SC_STATUS_PROCESS_INFO, Some(buf), &mut need)?;
    }
    Ok(st)
}

#[derive(Serialize)]
pub struct SvcStatus {
    pub name: String,
    pub display_name: String,
    pub state: &'static str,
    pub startup: String,
    pub pid: u32,
}

pub fn status(query_s: &str) -> Result<SvcStatus> {
    let info = resolve(query_s)?;
    let s = open(&info.name, SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG)?;
    let st = query(&s)?;
    Ok(SvcStatus {
        startup: startup_type(&s).unwrap_or_else(|_| "?".into()),
        name: info.name,
        display_name: info.display_name,
        state: state_name(st.dwCurrentState),
        pid: st.dwProcessId,
    })
}

fn startup_type(s: &Sc) -> Result<String> {
    unsafe {
        let mut need = 0u32;
        let _ = QueryServiceConfigW(s.0, None, 0, &mut need);
        let mut buf = vec![0u8; need as usize];
        let cfg = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        QueryServiceConfigW(s.0, Some(cfg), need, &mut need)?;
        let t = (*cfg).dwStartType;
        let mut delayed = SERVICE_DELAYED_AUTO_START_INFO::default();
        let mut n2 = 0u32;
        let d = QueryServiceConfig2W(
            s.0,
            SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
            Some(std::slice::from_raw_parts_mut(&mut delayed as *mut _ as *mut u8, size_of::<SERVICE_DELAYED_AUTO_START_INFO>())),
            &mut n2,
        )
        .is_ok()
            && delayed.fDelayedAutostart.as_bool();
        Ok(match t {
            SERVICE_AUTO_START if d => "delayed",
            SERVICE_AUTO_START => "auto",
            SERVICE_DEMAND_START => "manual",
            SERVICE_DISABLED => "disabled",
            SERVICE_BOOT_START => "boot",
            SERVICE_SYSTEM_START => "system",
            _ => "?",
        }
        .into())
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Pause,
    Continue,
}

/// Wait until the service reaches `want` (or fail after `timeout_ms`).
fn wait_state(s: &Sc, want: SERVICE_STATUS_CURRENT_STATE, timeout_ms: u64) -> Result<()> {
    let start = std::time::Instant::now();
    loop {
        let st = query(s)?;
        if st.dwCurrentState == want {
            return Ok(());
        }
        if want == SERVICE_RUNNING && st.dwCurrentState == SERVICE_STOPPED && start.elapsed().as_millis() > 500 {
            bail!("the service stopped again right after starting (exit code {})", st.dwWin32ExitCode);
        }
        if start.elapsed().as_millis() as u64 > timeout_ms {
            bail!("timed out waiting for the service (it is '{}')", state_name(st.dwCurrentState));
        }
        crate::util::sleep_ms(100);
    }
}

/// Returns the resulting state.
pub fn control(query_s: &str, a: Action, timeout_ms: u64) -> Result<String> {
    let info = resolve(query_s)?;
    let access = SERVICE_START | SERVICE_STOP | SERVICE_PAUSE_CONTINUE | SERVICE_QUERY_STATUS;
    let s = open(&info.name, access)?;
    let what = format!("{} ({})", info.display_name, info.name);
    let send = |code: u32| -> Result<()> {
        let mut st = SERVICE_STATUS::default();
        unsafe { ControlService(s.0, code, &mut st).map_err(|e| friendly(e, &what)) }
    };
    let stop = || -> Result<()> {
        if query(&s)?.dwCurrentState != SERVICE_STOPPED {
            send(SERVICE_CONTROL_STOP)?;
            wait_state(&s, SERVICE_STOPPED, timeout_ms)?;
        }
        Ok(())
    };
    let start = || -> Result<()> {
        if query(&s)?.dwCurrentState != SERVICE_RUNNING {
            unsafe { StartServiceW(s.0, None).map_err(|e| friendly(e, &what))? };
            wait_state(&s, SERVICE_RUNNING, timeout_ms)?;
        }
        Ok(())
    };
    match a {
        Action::Start => start()?,
        Action::Stop => stop()?,
        Action::Restart => {
            stop()?;
            start()?;
        }
        Action::Pause => {
            send(SERVICE_CONTROL_PAUSE)?;
            wait_state(&s, SERVICE_PAUSED, timeout_ms)?;
        }
        Action::Continue => {
            send(SERVICE_CONTROL_CONTINUE)?;
            wait_state(&s, SERVICE_RUNNING, timeout_ms)?;
        }
    }
    Ok(format!("{what}: {}", state_name(query(&s)?.dwCurrentState)))
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Startup {
    #[value(alias = "automatic")]
    Auto,
    #[value(alias = "delayed-auto")]
    Delayed,
    #[value(alias = "demand")]
    Manual,
    #[value(alias = "off")]
    Disabled,
}

pub fn set_startup(query_s: &str, t: Startup) -> Result<String> {
    let info = resolve(query_s)?;
    let s = open(&info.name, SERVICE_CHANGE_CONFIG | SERVICE_QUERY_CONFIG)?;
    let what = format!("{} ({})", info.display_name, info.name);
    let st = match t {
        Startup::Auto | Startup::Delayed => SERVICE_AUTO_START,
        Startup::Manual => SERVICE_DEMAND_START,
        Startup::Disabled => SERVICE_DISABLED,
    };
    unsafe {
        ChangeServiceConfigW(s.0, ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE), st, SERVICE_ERROR(SERVICE_NO_CHANGE), PCWSTR::null(), PCWSTR::null(), None, PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), PCWSTR::null())
            .map_err(|e| friendly(e, &what))?;
        if matches!(t, Startup::Auto | Startup::Delayed) {
            let d = SERVICE_DELAYED_AUTO_START_INFO { fDelayedAutostart: matches!(t, Startup::Delayed).into() };
            ChangeServiceConfig2W(s.0, SERVICE_CONFIG_DELAYED_AUTO_START_INFO, Some(&d as *const _ as *const _)).map_err(|e| friendly(e, &what))?;
        }
    }
    Ok(format!("{what}: startup {}", startup_type(&s)?))
}
