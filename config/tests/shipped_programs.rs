// SPDX-License-Identifier: MPL-2.0

//! Every command in the shipped `system_actions` runs only what Kora installs.

use cosmic_settings_config::shortcuts::action::System;
use std::{
    collections::BTreeMap,
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

/// The programs a command may run, each with the Kora package that puts it on the session's
/// `PATH` (kora's `modules/services/cosmic.nix`, `modules/default.nix` and `package-list.txt`).
/// A program missing here is not installed, so a shortcut that runs it does nothing.
const PROGRAMS: &[(&str, &str)] = &[
    ("busctl", "systemd"),
    ("cosmic-osd", "cosmic-osd"),
    ("gtk-launch", "gtk3"),
    ("kora-launch", "kora-workspaces"),
    ("kora-launcher", "kora-launcher"),
    ("kora-panel", "kora-panel"),
    ("kora-settings", "kora-settings"),
    ("loginctl", "systemd"),
    ("playerctl", "playerctl"),
    ("systemctl", "systemd"),
    ("wpctl", "wireplumber"),
    ("xdg-settings", "xdg-utils"),
];

/// The desktop files a command may start, each with its Kora package.
const DESKTOP_FILES: &[(&str, &str)] = &[
    ("inc.kora.Chord.desktop", "chord"),
    ("inc.kora.explorer.desktop", "kora-explorer"),
    ("kora-term.desktop", "kora-term"),
    (DEFAULT_BROWSER, "firefox"),
];

/// Kora's default browser, which the stand-in `xdg-settings` names.
const DEFAULT_BROWSER: &str = "firefox.desktop";

/// Commands that name a program Kora does not install, each with why it stays.
const NOT_INSTALLED: &[(System, &str)] = &[
    // No key is bound to it. The compositor runs it only where Kora Capture, which owns the
    // capture keys, is missing.
    (System::Screenshot, "cosmic-screenshot"),
];

fn shipped() -> BTreeMap<System, String> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../data/system_actions.ron");
    ron::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

/// A scratch `PATH` holding a stand-in for each of [`PROGRAMS`] and nothing else.
struct Machine {
    root: PathBuf,
}

impl Machine {
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("cosmic-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let machine = Self { root };
        fs::create_dir_all(machine.bin()).unwrap();
        for (program, _) in PROGRAMS {
            let does = match *program {
                // Runs what follows `--`, as the real one does inside the workspace.
                "kora-launch" => {
                    "until [ \"$1\" = -- ]; do shift; done; shift; exec \"$@\"".to_owned()
                }
                "xdg-settings" => format!("echo {DEFAULT_BROWSER}"),
                _ => String::new(),
            };
            let script = format!(
                "#!/bin/sh\necho \"{program} $*\" >> '{}'\n{does}\n",
                machine.log().display()
            );
            let path = machine.bin().join(program);
            fs::write(&path, script).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The shell is part of the system, not something a command may be missing.
        symlink("/bin/sh", machine.bin().join("sh")).unwrap();
        machine
    }

    fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }

    fn log(&self) -> PathBuf {
        self.root.join("log")
    }

    /// Runs `command` as the compositor does, and returns what it ran, one program a line.
    fn run(&self, command: &str, workspaces: &str, selection: &str) -> Vec<String> {
        let _ = fs::remove_file(self.log());
        let status = Command::new("/bin/sh")
            .args(["-c", command])
            .env("PATH", self.bin())
            .env("COSMIC_WORKSPACES", workspaces)
            .env("KORA_FOCUSED_SELECTION", selection)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "a program Kora does not install, with COSMIC_WORKSPACES={workspaces:?}: {command}"
        );
        let log = fs::read_to_string(self.log()).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn every_command_runs_what_kora_installs() {
    let machine = Machine::new("programs");
    for (action, command) in shipped() {
        if let Some((_, program)) = NOT_INSTALLED.iter().find(|(known, _)| *known == action) {
            assert_eq!(
                command, *program,
                "{action:?} changed: drop it from NOT_INSTALLED"
            );
            continue;
        }
        for workspaces in ["", "1"] {
            for selection in ["", "1"] {
                let ran = machine.run(&command, workspaces, selection);
                assert!(!ran.is_empty(), "{action:?} runs nothing: {command}");
                for desktop in ran
                    .iter()
                    .filter_map(|line| line.strip_prefix("gtk-launch "))
                {
                    assert!(
                        DESKTOP_FILES.iter().any(|(file, _)| *file == desktop),
                        "{action:?} starts {desktop}, which Kora does not install"
                    );
                }
            }
        }
    }
}

#[test]
fn apps_open_in_the_active_workspace() {
    let machine = Machine::new("apps");
    let actions = shipped();
    for (action, desktop) in [
        (System::Terminal, "kora-term.desktop"),
        (System::HomeFolder, "inc.kora.explorer.desktop"),
    ] {
        let start = format!("gtk-launch {desktop}");
        assert_eq!(
            machine.run(&actions[&action], "1", ""),
            [format!("kora-launch -- {start}"), start.clone()],
            "{action:?}"
        );
        assert_eq!(
            machine.run(&actions[&action], "", ""),
            [start],
            "{action:?}"
        );
    }

    // The browser is the workspace's choice, so it is asked for inside the workspace.
    let browser = machine.run(&actions[&System::WebBrowser], "1", "");
    assert!(
        browser[0].starts_with("kora-launch -- sh -c "),
        "{browser:?}"
    );
    assert_eq!(
        browser[1..],
        [
            "xdg-settings get default-web-browser".to_owned(),
            format!("gtk-launch {DEFAULT_BROWSER}"),
        ]
    );
    assert_eq!(
        machine.run(&actions[&System::WebBrowser], "", ""),
        [
            "xdg-settings get default-web-browser".to_owned(),
            format!("gtk-launch {DEFAULT_BROWSER}"),
        ]
    );
}

#[test]
fn kora_has_one_launcher_and_no_calculator() {
    let actions = shipped();
    assert_eq!(actions[&System::Launcher], actions[&System::Spotlight]);
    // The compositor binds no key to it either.
    assert!(!actions.contains_key(&System::Calculator));
}
