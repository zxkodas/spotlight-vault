use std::fs;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Shell::{DWPOS_FILL, DesktopWallpaper, IDesktopWallpaper};
use windows::core::{HSTRING, PCWSTR};

const TASK: &str = "Spotlight Vault daily fetch";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Call this on its own thread: it sets up COM for the calling thread.
pub fn set_wallpaper(photo: &Path) -> Result<(), String> {
    if !photo.is_file() {
        return Err("the photo file is missing".into());
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let desktop: IDesktopWallpaper =
            CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).map_err(|e| e.message())?;
        desktop.SetPosition(DWPOS_FILL).map_err(|e| e.message())?;
        desktop
            .SetWallpaper(PCWSTR::null(), &HSTRING::from(photo))
            .map_err(|e| e.message())
    }
}

pub fn show_in_folder(photo: &Path) -> Result<(), String> {
    if !photo.is_file() {
        return Err("the photo file is missing".into());
    }
    // Explorer needs the quotes around the path only, which normal argument quoting gets wrong.
    Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", photo.display()))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn daily_task_exists() -> bool {
    schtasks(&["/Query", "/TN", TASK]).is_ok()
}

pub fn set_daily_task(root: &Path, on: bool) -> Result<(), String> {
    if !on {
        return schtasks(&["/Delete", "/TN", TASK, "/F"]);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let user = format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    );
    let file = root.join("daily-task.xml");
    // Task Scheduler only accepts UTF-16 files with a byte order mark.
    let utf16: Vec<u8> = std::iter::once(0xFEFF)
        .chain(task_xml(&exe, root, &user).encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    fs::write(&file, utf16).map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    let result = schtasks(&["/Create", "/TN", TASK, "/XML", &file.to_string_lossy(), "/F"]);
    let _ = fs::remove_file(&file);
    result
}

fn task_xml(exe: &Path, root: &Path, user: &str) -> String {
    let (exe, root, user) = (escape(&exe.to_string_lossy()), escape(&root.to_string_lossy()), escape(user));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Adds new Windows Spotlight photos to {root}. Turn it off in Spotlight Vault.</Description></RegistrationInfo>
  <Triggers><CalendarTrigger>
    <StartBoundary>2026-01-01T12:00:00</StartBoundary><Enabled>true</Enabled>
    <ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay>
  </CalendarTrigger></Triggers>
  <Principals><Principal id="Author">
    <UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>true</RunOnlyIfNetworkAvailable>
    <ExecutionTimeLimit>PT3H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>--fetch</Arguments></Exec></Actions>
</Task>"#
    )
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn schtasks(args: &[&str]) -> Result<(), String> {
    let out = Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_answers_wallpaper_calls() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let desktop: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).unwrap();
            desktop.GetPosition().unwrap();
        }
        assert!(set_wallpaper(Path::new("missing.jpg")).is_err());
        assert!(show_in_folder(Path::new("missing.jpg")).is_err());
    }

    #[test]
    fn task_paths_are_escaped() {
        let xml = task_xml(Path::new(r"D:\A & B\app.exe"), Path::new(r"D:\A & B"), "PC\\me");
        assert!(xml.contains(r"<Command>D:\A &amp; B\app.exe</Command>"));
    }
}
