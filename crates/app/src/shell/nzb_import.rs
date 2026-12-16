//! Import NZB from a system file dialog, a dropped file or a typed path.
//! The dialog is an external helper process: it never blocks the egui thread
//! and adds no linked dependency.
use super::*;

impl Browser {
    /// Ask the desktop for an `.nzb` file. Falls back to the path field when
    /// no dialog helper is installed.
    pub(super) fn choose_nzb(&mut self) {
        if self.nzb_pick.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.nzb_pick = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(system_dialog());
        });
    }

    pub(super) fn pump_nzb_import(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.nzb_pick.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.nzb_pick = None;
            match result {
                Ok(Some(path)) => self.import_nzb_file(&path),
                Ok(None) => {}
                Err(reason) => {
                    self.nzb_path_open = true;
                    self.screen = Screen::Queue;
                    self.notice = format!("{reason} Paste the .nzb path instead.");
                }
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        for path in dropped {
            if is_nzb(&path) {
                self.import_nzb_file(&path);
            } else {
                self.notice = "Only .nzb files can be dropped here.".into();
            }
        }
    }

    pub(super) fn import_typed_nzb(&mut self) {
        let path = PathBuf::from(self.nzb_path.trim());
        if path.as_os_str().is_empty() {
            self.notice = "Choose an NZB path first.".into();
            return;
        }
        self.import_nzb_file(&path);
    }

    /// Queue an NZB. Its repair volumes are deferred and fetched automatically
    /// only when the payload turns out to be incomplete.
    pub(super) fn import_nzb_file(&mut self, path: &Path) {
        match std::fs::read_to_string(path) {
            Ok(xml) => {
                let dest = self.configured_downloads_dir();
                self.handle.send(Command::ImportNzb { xml, dest });
                self.nzb_path.clear();
                self.nzb_path_open = false;
                self.open_transfers();
                self.notice = format!(
                    "Importing {} · repair files are fetched only if needed.",
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("NZB")
                );
            }
            Err(error) => self.notice = format!("nzb file: {error}"),
        }
    }

    /// Show the live transfer list, where each download reports its stage.
    pub(super) fn open_transfers(&mut self) {
        self.screen = Screen::Queue;
        self.overlay = None;
        self.preview_post = None;
        self.show_transfers = true;
    }
}

fn is_nzb(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("nzb"))
}

/// `Ok(None)` means the user cancelled; `Err` means no helper could be started.
fn system_dialog() -> Result<Option<PathBuf>, String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    let helpers: &[(&str, &[&str])] = &[
        (
            "zenity",
            &[
                "--file-selection",
                "--title=Import NZB",
                "--file-filter=NZB files | *.nzb *.NZB",
                "--file-filter=All files | *",
            ],
        ),
        (
            "kdialog",
            &["--title", "Import NZB", "--getopenfilename", ".", "*.nzb"],
        ),
    ];
    #[cfg(target_os = "macos")]
    let helpers: &[(&str, &[&str])] = &[(
        "osascript",
        &[
            "-e",
            "POSIX path of (choose file with prompt \"Import NZB\")",
        ],
    )];
    #[cfg(target_os = "windows")]
    let helpers: &[(&str, &[&str])] = &[(
        "powershell.exe",
        &[
            "-NoProfile",
            "-STA",
            "-Command",
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Filter = 'NZB files (*.nzb)|*.nzb|All files (*.*)|*.*'; if ($d.ShowDialog() -eq 'OK') { [Console]::Out.Write($d.FileName) }",
        ],
    )];
    for (program, arguments) in helpers {
        let output = match std::process::Command::new(program)
            .args(*arguments)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("Could not open a file dialog: {error}.")),
        };
        let chosen = String::from_utf8_lossy(&output.stdout);
        let chosen = chosen.trim_end_matches(['\r', '\n']);
        return Ok((output.status.success() && !chosen.is_empty()).then(|| PathBuf::from(chosen)));
    }
    Err("No system file dialog is available.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nzb_extensions_are_accepted_for_dropped_files() {
        assert!(is_nzb(Path::new("/tmp/Example.NZB")));
        assert!(is_nzb(Path::new("release.nzb")));
        assert!(!is_nzb(Path::new("release.nzb.txt")));
        assert!(!is_nzb(Path::new("nzb")));
    }
}
