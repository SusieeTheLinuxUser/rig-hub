//! "Start with the computer" on Linux: a .desktop file in ~/.config/autostart, which every
//! desktop reads. The file itself is the setting, so the desktop's own autostart page and
//! this switch can't disagree.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

fn file() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("autostart/rig-hub.desktop"))
}

pub fn is_on() -> bool {
    file().and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|t| enabled(&t))
}

/// Some desktops switch an entry off by marking it instead of deleting it.
fn enabled(text: &str) -> bool {
    !text.lines().map(|l| l.replace(' ', "")).any(|l| l == "Hidden=true" || l == "X-GNOME-Autostart-enabled=false")
}

pub fn set(on: bool) -> Result<()> {
    let path = file().context("no config folder")?;
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).context("couldn't remove the autostart entry"),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    if !crate::write_atomic(&path, entry(&std::env::current_exe()?)?, false) {
        bail!("couldn't write {}", path.display());
    }
    Ok(())
}

fn entry(exe: &Path) -> Result<String> {
    // after an update the running program's own file is gone and Linux says so in the name
    let exe = exe.to_str().context("the program's path isn't plain text")?.trim_end_matches(" (deleted)");
    if exe.chars().any(|c| c.is_control()) {
        bail!("the program's path has odd characters in it");
    }
    // the quoting rules of the desktop entry format, which unescapes twice
    let mut quoted = String::new();
    for c in exe.chars() {
        match c {
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '`' | '$' => quoted.extend([r"\\", &c.to_string()]),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Rig Hub\nComment=Starts in the tray\nExec=\"{quoted}\" --tray\nIcon=rig-hub\nX-GNOME-Autostart-enabled=true\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entry_starts_this_program_in_the_tray() {
        let e = entry(Path::new("/home/a b/.local/bin/rig-hub (deleted)")).unwrap();
        assert!(e.contains("\nExec=\"/home/a b/.local/bin/rig-hub\" --tray\n"), "{e}");
        assert!(enabled(&e));
        assert!(entry(Path::new("/x/100%$a")).unwrap().contains(r#"Exec="/x/100%%\\$a" --tray"#));
        assert!(entry(Path::new("/x\nExec=evil")).is_err());
    }

    #[test]
    fn an_entry_the_desktop_switched_off_is_off() {
        assert!(!enabled("[Desktop Entry]\nExec=x\nHidden=true\n"));
        assert!(!enabled("X-GNOME-Autostart-enabled = false"));
    }
}
