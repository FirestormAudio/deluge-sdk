//! `cargo deluge new`: scaffold a new Deluge app crate from baked-in templates.

use std::env;
use std::path::{Path, PathBuf};

use crate::util::write;

// Copies of the SDK's own build setup, kept inside the crate so it packages on its own.
// `templates_match_the_sdk_sources` fails if one drifts from the file it copies.
const TPL_BUILD_RS: &str = include_str!("../templates/build.rs");
const TPL_TOOLCHAIN: &str = include_str!("../templates/rust-toolchain.toml");
// The J-Link bring-up script (referenced by launch.json).
pub(crate) const TPL_JLINK: &str = include_str!("../templates/rza1_debug.JLinkScript");

// Static project + editor templates, kept as real files under `templates/` so
// they are edited as files rather than as Rust string literals.
const TPL_MAIN: &str = include_str!("../templates/src/main.rs");
const TPL_CARGO_CONFIG: &str = include_str!("../templates/cargo/config.toml");
const TPL_GITIGNORE: &str = include_str!("../templates/gitignore");
const TPL_VSCODE_EXTENSIONS: &str = include_str!("../templates/vscode/extensions.json");
const TPL_VSCODE_SETTINGS: &str = include_str!("../templates/vscode/settings.json");
const TPL_VSCODE_TASKS: &str = include_str!("../templates/vscode/tasks.json");
// `__APP_NAME__` is substituted with the app name (the debug ELF path).
const TPL_VSCODE_LAUNCH: &str = include_str!("../templates/vscode/launch.json");

pub(crate) fn cmd_new(args: &[String]) -> Result<(), String> {
    let name = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .ok_or("`new` requires an app name: cargo deluge new <name>")?;
    validate_app_name(name)?;

    let dir = PathBuf::from(name);
    if dir.exists() {
        return Err(format!("`{}` already exists", dir.display()));
    }

    // Point the new app at the SDK checkout it was created in, if any;
    // otherwise at the published crate.
    let sdk = env::current_dir()
        .ok()
        .and_then(|d| find_sdk_deluge_from(&d));
    if sdk.is_none() {
        eprintln!(
            "note: not inside an SDK checkout; depending on the published \
             `deluge-sdk`. Edit Cargo.toml to point at a local checkout if needed."
        );
    }
    let deluge_dep = deluge_dep(sdk.as_deref());

    scaffold(&dir, name, &deluge_dep)?;

    println!("created Deluge app `{name}`");
    println!("  cd {name}");
    println!("  cargo deluge sim        # run in the desktop simulator (no hardware)");
    println!("  cargo deluge run        # build + upload over USB (DEV MODE)");
    println!("  cargo deluge deploy --dest <sd-mount>   # or copy to the SD card");
    Ok(())
}

/// An app name must be a single path-safe token (letters, digits, `_`, `-`).
fn validate_app_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("app name must not be empty".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "invalid app name `{name}` (use letters, digits, _ or -)"
        ));
    }
    Ok(())
}

/// Write the canonical app file-set into `dir` (already verified not to exist).
/// Split out from [`cmd_new`] so the full scaffold is testable in a temp dir.
fn scaffold(dir: &Path, name: &str, deluge_dep: &str) -> Result<(), String> {
    write(&dir.join("Cargo.toml"), &cargo_toml(name, deluge_dep))?;
    write(&dir.join("rust-toolchain.toml"), TPL_TOOLCHAIN)?;
    write(&dir.join(".cargo/config.toml"), TPL_CARGO_CONFIG)?;
    write(&dir.join("build.rs"), TPL_BUILD_RS)?;
    write(&dir.join("src/main.rs"), TPL_MAIN)?;
    write(&dir.join(".gitignore"), TPL_GITIGNORE)?;

    // VS Code integration: recommended extensions, rust-analyzer set up for the
    // bare-metal target, `cargo deluge` tasks, and a J-Link debug config. The
    // launch config loads `rza1_debug.JLinkScript`, scaffolded alongside, and
    // points at the app's debug ELF (hence the name substitution).
    write(&dir.join(".vscode/extensions.json"), TPL_VSCODE_EXTENSIONS)?;
    write(&dir.join(".vscode/settings.json"), TPL_VSCODE_SETTINGS)?;
    write(&dir.join(".vscode/tasks.json"), TPL_VSCODE_TASKS)?;
    write(
        &dir.join(".vscode/launch.json"),
        &TPL_VSCODE_LAUNCH.replace("__APP_NAME__", name),
    )?;
    write(&dir.join("rza1_debug.JLinkScript"), TPL_JLINK)?;
    Ok(())
}

/// Walk up from the current directory looking for the SDK's `deluge` crate.
fn find_sdk_deluge_from(start: &Path) -> Option<PathBuf> {
    let mut dir = start.to_path_buf();
    loop {
        let candidate = dir.join("crates/deluge-sdk");
        if candidate.join("Cargo.toml").is_file() {
            return Some(candidate.canonicalize().unwrap_or(candidate));
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// The app's `deluge` dependency: the SDK crate at `sdk` if given, else the one
/// published one. Either way it is the `deluge-sdk` package, imported as
/// `deluge`.
fn deluge_dep(sdk: Option<&Path>) -> String {
    match sdk {
        Some(p) => format!(
            "deluge = {{ package = \"deluge-sdk\", path = {:?} }}",
            p.display().to_string()
        ),
        None => "deluge = { package = \"deluge-sdk\", version = \"0.1\" }".to_string(),
    }
}

// ── templates ───────────────────────────────────────────────────────────────

fn cargo_toml(name: &str, deluge_dep: &str) -> String {
    format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

# Standalone app: declare its own (empty) workspace so it doesn't get pulled
# into a surrounding workspace.
[workspace]

[[bin]]
name = "{name}"
test = false

[dependencies]
{deluge_dep}
# The SDK owns the async executor (selected per-target), so apps depend only on
# `deluge` for it. embassy-time is used directly for `Timer`.
embassy-time = {{ version = "0.5", features = ["tick-hz-1_000_000"] }}

[features]
default = []
## Opt-in event stream: `log` calls and `dlog` sites as frames on RTT (SEGGER), read over a
## debug probe; off by default (reserves no RAM).
events = ["deluge/events"]
## The event stream over the USB cable as well, no probe needed: `cargo deluge log` or
## `cargo deluge view --usb` reads it.
usb-log = ["events", "deluge/usb-log"]
## Desktop simulator backend; `cargo deluge sim` enables it.
sim = ["deluge/sim"]
## Native Linux backend; build with `cargo deluge linux --features linux`.
linux = ["deluge/linux"]

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
debug = true
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TARGET;
    use crate::build::parse_package_name;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    // ---- validate_app_name -------------------------------------------------

    #[test]
    fn app_name_accepts_valid() {
        for n in ["app", "my_app", "my-app", "app123", "A1-b_2"] {
            assert!(validate_app_name(n).is_ok(), "{n} should be valid");
        }
    }

    #[test]
    fn app_name_rejects_invalid() {
        for n in ["", "my app", "app/evil", "../esc", "app.rs", "app!"] {
            assert!(validate_app_name(n).is_err(), "{n:?} should be rejected");
        }
    }

    // ---- templates ---------------------------------------------------------

    #[test]
    fn cargo_toml_template_is_coherent() {
        let t = cargo_toml("blinky", "deluge = \"0.1\"");
        assert!(t.contains("name = \"blinky\""));
        assert!(t.contains("deluge = \"0.1\""));
        // The SDK owns the executor; apps don't depend on embassy-executor.
        assert!(!t.contains("embassy-executor"));
        assert!(t.contains("embassy-time"));
        assert!(t.contains("events = [\"deluge/events\"]"));
        assert!(t.contains("usb-log = [\"events\", \"deluge/usb-log\"]"));
        // The parser must be able to read the name back out.
        assert_eq!(parse_package_name(&t).as_deref(), Some("blinky"));
    }

    #[test]
    fn main_rs_template_is_an_app() {
        // Crate attrs are target-gated so the same source builds for the device
        // and the host simulator.
        assert!(TPL_MAIN.contains(r#"#![cfg_attr(target_os = "none", no_std)]"#));
        assert!(TPL_MAIN.contains(r#"#![cfg_attr(target_os = "none", no_main)]"#));
        assert!(TPL_MAIN.contains("#[deluge::app]"));
        assert!(TPL_MAIN.contains("async fn main"));
    }

    #[test]
    fn baked_in_templates_nonempty() {
        assert!(!TPL_BUILD_RS.is_empty());
        assert!(!TPL_TOOLCHAIN.is_empty());
        assert!(TPL_TOOLCHAIN.contains("armv7a-none-eabihf"));
        assert!(TPL_CARGO_CONFIG.contains("build-std"));
        assert!(!TPL_JLINK.is_empty());
        assert_eq!(TARGET, "armv7a-none-eabihf");
    }

    #[test]
    fn vscode_templates_are_valid_and_unsubstituted() {
        // The four .vscode files ship non-empty.
        for t in [
            TPL_VSCODE_EXTENSIONS,
            TPL_VSCODE_SETTINGS,
            TPL_VSCODE_TASKS,
            TPL_VSCODE_LAUNCH,
        ] {
            assert!(!t.is_empty());
        }
        // Only launch.json carries the app-name placeholder; it must still be
        // present in the template (substituted at scaffold time).
        assert!(TPL_VSCODE_LAUNCH.contains("__APP_NAME__"));
        assert!(!TPL_VSCODE_EXTENSIONS.contains("__APP_NAME__"));
        // The default build task is the USB run command.
        assert!(TPL_VSCODE_TASKS.contains("cargo deluge run"));
    }

    // ---- scaffold (full file-set into a temp dir, no chdir) ----------------

    /// Unique temp directory; zero-dependency (no `tempfile` crate), cleaned up
    /// by the returned guard's `Drop`.
    struct TmpDir(PathBuf);
    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn tmpdir() -> TmpDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = env::temp_dir().join(format!(
            "cargo-deluge-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        TmpDir(p)
    }

    #[test]
    fn scaffold_writes_expected_file_set() {
        let tmp = tmpdir();
        let app = tmp.0.join("my-app");
        scaffold(&app, "my-app", "deluge = \"0.1\"").unwrap();

        for f in [
            "Cargo.toml",
            "rust-toolchain.toml",
            ".cargo/config.toml",
            "build.rs",
            "src/main.rs",
            ".gitignore",
            ".vscode/extensions.json",
            ".vscode/settings.json",
            ".vscode/tasks.json",
            ".vscode/launch.json",
            "rza1_debug.JLinkScript",
        ] {
            assert!(app.join(f).is_file(), "missing scaffolded file: {f}");
        }
        // The board crate provides the memory layout; a scaffolded app carries none.
        assert!(!app.join("memory.x").exists());
        assert!(!app.join("memory_rtt.x").exists());

        let cargo = fs::read_to_string(app.join("Cargo.toml")).unwrap();
        assert_eq!(parse_package_name(&cargo).as_deref(), Some("my-app"));
        assert!(
            fs::read_to_string(app.join(".gitignore"))
                .unwrap()
                .contains("/target")
        );

        // launch.json must have the app name substituted in (the debug ELF path)
        // and no leftover placeholder.
        let launch = fs::read_to_string(app.join(".vscode/launch.json")).unwrap();
        assert!(
            launch.contains("debug/my-app"),
            "app name not substituted: {launch}"
        );
        assert!(
            !launch.contains("__APP_NAME__"),
            "placeholder left in launch.json"
        );
    }

    #[test]
    fn finds_the_sdk_crate_from_anywhere_inside_the_repo() {
        let root = tmpdir();
        let sdk = root.0.join("crates/deluge-sdk");
        fs::create_dir_all(&sdk).unwrap();
        fs::write(sdk.join("Cargo.toml"), "[package]\nname = \"deluge-sdk\"\n").unwrap();
        let deep = root.0.join("examples/baremetal/new_app");
        fs::create_dir_all(&deep).unwrap();
        let found = find_sdk_deluge_from(&deep).expect("SDK not found");
        assert_eq!(found, sdk.canonicalize().unwrap());
    }

    #[test]
    fn the_deluge_dependency_names_the_sdk_package() {
        // The crate is `deluge-sdk`; `deluge` on crates.io is an unrelated
        // library. Both forms must import it as `deluge`.
        let local = deluge_dep(Some(Path::new("/sdk/crates/deluge-sdk")));
        assert!(local.starts_with("deluge = {"), "{local}");
        assert!(local.contains("package = \"deluge-sdk\""), "{local}");
        assert!(
            local.contains("path = \"/sdk/crates/deluge-sdk\""),
            "{local}"
        );
        let remote = deluge_dep(None);
        assert!(remote.contains("package = \"deluge-sdk\""), "{remote}");
        assert!(remote.contains("version = \"0.1\""), "{remote}");
    }

    #[test]
    fn cargo_toml_template_declares_the_sim_feature() {
        // `cargo deluge sim` enables it; without it the SDK has no host runtime.
        let t = cargo_toml("app", "deluge = \"0.1\"");
        assert!(t.contains("sim = [\"deluge/sim\"]"), "{t}");
    }

    #[test]
    fn templates_match_the_sdk_sources() {
        // In an SDK checkout, each copied template must equal the file it copies. A
        // packaged crate has no checkout around it, so there is nothing to compare.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for (copy, source) in [
            (TPL_BUILD_RS, "examples/baremetal/blinky/build.rs"),
            (TPL_TOOLCHAIN, "rust-toolchain.toml"),
            (TPL_JLINK, "rza1_debug.JLinkScript"),
        ] {
            if let Ok(canonical) = fs::read_to_string(root.join(source)) {
                assert_eq!(
                    copy, canonical,
                    "templates/ copy of {source} is out of date"
                );
            }
        }
    }

    #[test]
    fn cargo_toml_template_declares_the_linux_feature() {
        // `#[deluge::app]` emits a `feature = "linux"` entry point into the app, so
        // the app must declare the feature or every build warns `unexpected_cfgs`.
        let t = cargo_toml("app", "deluge = \"0.1\"");
        assert!(t.contains("linux = [\"deluge/linux\"]"), "{t}");
    }
}
