//! Start with the desktop: one file in the user's own autostart folder.

use std::path::PathBuf;

fn file() -> PathBuf {
    gtk::glib::user_config_dir().join("autostart/drivon.desktop")
}

/// A path in an `Exec` line: quoted, with what is special there escaped.
fn quoted(path: &str) -> String {
    let mut out = String::from("\"");
    for c in path.chars() {
        match c {
            '"' | '`' | '$' | '\\' => out.extend(['\\', '\\', c]),
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out + "\""
}

pub fn set(on: bool) -> Result<(), String> {
    let file = file();
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Could not change the startup setting: {e}"))
            }
            _ => Ok(()),
        };
    }
    let exe = std::env::current_exe().map_err(|e| format!("Could not find DriVon's own file: {e}"))?;
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=DriVon\nComment=Talk, and your computer does it\n\
         Exec={} --hidden\nIcon=drivon\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        quoted(&exe.to_string_lossy())
    );
    file.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&file, text))
        .map_err(|e| format!("Could not change the startup setting: {e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_path_is_quoted_for_a_desktop_file() {
        assert_eq!(super::quoted("/opt/drivon/drivon"), "\"/opt/drivon/drivon\"");
        assert_eq!(super::quoted("/a b/50%$x"), "\"/a b/50%%\\\\$x\"");
    }
}
