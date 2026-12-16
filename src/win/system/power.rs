use std::mem::size_of;

use anyhow::{Context, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
use windows::Win32::Security::*;
use windows::Win32::System::Power::*;
use windows::Win32::System::Shutdown::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

use crate::display::{MonPower, monitor_power};
use crate::util::h;

pub fn lock() -> Result<()> {
    unsafe { LockWorkStation()? };
    Ok(())
}

pub fn modern_standby() -> bool {
    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    unsafe { GetPwrCapabilities(&mut caps) && caps.AoAc }
}

/// SetSuspendState called properly (not through rundll32, which is why `nircmd standby`-style
/// scripts often hibernated instead). On Modern Standby (S0ix) machines S3 does not exist;
/// turning the display off is what actually enters standby there.
pub fn sleep(force: bool) -> Result<()> {
    debug!("power: modern standby (S0ix) = {}", modern_standby());
    if modern_standby() {
        return monitor_power(MonPower::Off, 300);
    }
    debug!("power: SetSuspendState(hibernate=false, force={force})");
    if !unsafe { SetSuspendState(false, force, false) } {
        anyhow::bail!("SetSuspendState failed: {}", windows::core::Error::from_win32());
    }
    Ok(())
}

pub fn hibernate(force: bool) -> Result<()> {
    if !unsafe { SetSuspendState(true, force, false) } {
        anyhow::bail!(
            "hibernate failed (is hibernation enabled? `powercfg /hibernate on`): {}",
            windows::core::Error::from_win32()
        );
    }
    Ok(())
}

fn enable_privilege(name: PCWSTR) -> Result<()> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok)?;
        let mut luid = LUID::default();
        LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid)?;
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
        };
        let r = AdjustTokenPrivileges(tok, false, Some(&tp), size_of::<TOKEN_PRIVILEGES>() as u32, None, None);
        let _ = CloseHandle(tok);
        r?;
    }
    Ok(())
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Exit {
    Shutdown,
    Reboot,
    Logoff,
}

pub fn exit_windows(kind: Exit, force: bool, delay_s: u32, message: Option<&str>) -> Result<()> {
    let reason = SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_MINOR_OTHER | SHTDN_REASON_FLAG_PLANNED;
    if kind == Exit::Logoff {
        let flags = EWX_LOGOFF | if force { EWX_FORCE } else { EWX_FORCEIFHUNG };
        unsafe { ExitWindowsEx(flags, reason)? };
        return Ok(());
    }
    enable_privilege(SE_SHUTDOWN_NAME).context("enable SeShutdownPrivilege")?;
    debug!("power: SeShutdownPrivilege enabled; kind={} force={force} delay={delay_s}s", match kind { Exit::Shutdown => "shutdown", Exit::Reboot => "reboot", Exit::Logoff => "logoff" });
    if delay_s > 0 || message.is_some() {
        let msg = message.map(h);
        unsafe {
            InitiateSystemShutdownExW(
                PCWSTR::null(),
                msg.as_ref().map(|m| PCWSTR(m.as_ptr())).unwrap_or(PCWSTR::null()),
                delay_s,
                force,
                kind == Exit::Reboot,
                reason,
            )?;
        }
    } else {
        let base = if kind == Exit::Reboot { EWX_REBOOT } else { EWX_SHUTDOWN | EWX_POWEROFF };
        let flags = base | if force { EWX_FORCE } else { EWX_FORCEIFHUNG };
        unsafe { ExitWindowsEx(flags, reason)? };
    }
    Ok(())
}

pub fn abort_shutdown() -> Result<()> {
    enable_privilege(SE_SHUTDOWN_NAME)?;
    unsafe { AbortSystemShutdownW(PCWSTR::null())? };
    Ok(())
}

pub fn screensaver() -> Result<()> {
    unsafe {
        let w = GetDesktopWindow();
        DefWindowProcW(w, WM_SYSCOMMAND, windows::Win32::Foundation::WPARAM(0xF140), windows::Win32::Foundation::LPARAM(0));
    }
    Ok(())
}

/// Screensaver settings (replaces screensavertimeout): timeout in seconds and/or on/off.
pub fn screensaver_settings(timeout_s: Option<u32>, active: Option<bool>) -> Result<(u32, bool)> {
    let flags = SPIF_UPDATEINIFILE | SPIF_SENDCHANGE;
    let policy = |e: windows::core::Error| {
        if e.code() == windows::Win32::Foundation::ERROR_ACCESS_DISABLED_BY_POLICY.to_hresult() {
            anyhow::anyhow!("the screensaver is controlled by Group Policy on this PC (an administrator's setting), so it can't be changed here")
        } else {
            e.into()
        }
    };
    unsafe {
        if let Some(t) = timeout_s {
            SystemParametersInfoW(SPI_SETSCREENSAVETIMEOUT, t, None, flags).map_err(policy)?;
        }
        if let Some(a) = active {
            SystemParametersInfoW(SPI_SETSCREENSAVEACTIVE, a as u32, None, flags).map_err(policy)?;
        }
        let mut t = 0u32;
        let mut a = windows::core::BOOL(0);
        SystemParametersInfoW(SPI_GETSCREENSAVETIMEOUT, 0, Some(&mut t as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))?;
        SystemParametersInfoW(SPI_GETSCREENSAVEACTIVE, 0, Some(&mut a as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))?;
        Ok((t, a.as_bool()))
    }
}

/// Prevent sleep (and optionally display-off) for `secs` seconds, or until killed (0 = forever).
pub fn keep_awake(secs: u64, display: bool) {
    let mut f = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
    if display {
        f |= ES_DISPLAY_REQUIRED;
    }
    unsafe { SetThreadExecutionState(f) };
    if secs == 0 {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
    std::thread::sleep(std::time::Duration::from_secs(secs));
    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
}
