//! Small helper binary used by `cargo lint` and `cargo fc lint` to invoke
//! `cargo clippy` with repo-specific defaults.
//!
//! This crate exists because we want a single command that:
//!
//! - behaves well when invoked directly via `cargo lint ...` (a Cargo alias)
//! - behaves well when invoked repeatedly by `cargo-feature-combinations` / `cargo fc`
//!   across feature matrices
//!
//! A key subtlety is that `cargo fc` uses `-p/--package` to select *which packages*
//! to iterate, but then runs cargo in each selected package's directory and does not
//! forward `-p` to the underlying cargo invocation. This wrapper therefore must not
//! require `-p`/`--manifest-path` to implement its "lint only this crate" semantics.

use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

/// Argument type accepted by [`run`].
///
/// This is intentionally small and implemented for common argv element types so
/// callers can forward `std::env::args_os()` or pass string-like arguments
/// without manual conversions.
pub trait Arg {
    /// Borrow this argument as an [`OsStr`].
    fn as_os_str(&self) -> &OsStr;
}

impl Arg for OsString {
    fn as_os_str(&self) -> &OsStr {
        OsString::as_os_str(self)
    }
}

impl Arg for &OsStr {
    fn as_os_str(&self) -> &OsStr {
        self
    }
}

impl Arg for &str {
    fn as_os_str(&self) -> &OsStr {
        OsStr::new(self)
    }
}

impl Arg for String {
    fn as_os_str(&self) -> &OsStr {
        OsStr::new(self)
    }
}

impl Arg for &String {
    fn as_os_str(&self) -> &OsStr {
        OsStr::new(self)
    }
}

#[derive(Debug, Clone, Copy)]
struct ScopeFlags {
    has_package: bool,
    has_workspace: bool,
    has_manifest_path: bool,
}

#[derive(Debug, Clone, Copy)]
struct FeatureSelectionFlags {
    has_all_features: bool,
    has_features: bool,
    has_no_default_features: bool,
}

#[derive(Debug, Clone, Copy)]
struct DetectedFlags {
    scope: ScopeFlags,
    feature_selection: FeatureSelectionFlags,
    has_no_deps: bool,
    has_target_selection: bool,
}

/// Split CLI arguments into cargo arguments and clippy arguments.
///
/// Cargo accepts extra arguments for the underlying tool (here: rustc/Clippy)
/// after a `--` separator. We need to preserve that split so we can inject
/// cargo-level flags (e.g. `--no-deps`) without interfering with user-provided
/// clippy flags.
#[must_use]
fn split_args_on_double_dash(args: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut cargo_args = Vec::new();
    let mut clippy_args = Vec::new();

    let mut seen_double_dash = false;
    for arg in args {
        if !seen_double_dash && arg == "--" {
            seen_double_dash = true;
            continue;
        }

        if seen_double_dash {
            clippy_args.push(arg);
        } else {
            cargo_args.push(arg);
        }
    }
    (cargo_args, clippy_args)
}

/// Whether `directory` is the root of its cargo workspace.
///
/// Answers `false` when cargo finds no workspace, because the inner cargo reports that error itself.
#[must_use]
fn is_workspace_root(directory: &Path) -> bool {
    std::process::Command::new("cargo")
        .args(["locate-project", "--workspace", "--message-format", "plain"])
        .current_dir(directory)
        .output()
        .is_ok_and(|output| {
            let manifest_path = String::from_utf8_lossy(&output.stdout);
            Path::new(manifest_path.trim_end()).parent() == Some(directory)
        })
}

/// Convert the exit code of a failed process to the range supported by [`ExitCode`].
///
/// Windows reports a crash as a status such as `0xC0000005`, which is negative as an `i32`.
#[must_use]
fn exit_code_from_i32(code: i32) -> u8 {
    u8::try_from(code).unwrap_or(u8::MAX)
}

/// Convert a platform-specific exit status into an `ExitCode`.
#[must_use]
fn exit_code_from_status(status: std::process::ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return exit_code_from_i32(code);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            let code = 128 + signal;
            return exit_code_from_i32(code);
        }
    }

    1
}

/// Returns the short option in `arg` that takes a value, such as `p` in `-p`, `-pfoo` and `-qp`.
#[must_use]
fn short_option(arg: &str) -> Option<char> {
    let letters = arg.strip_prefix('-')?;
    letters.chars().find(|letter| !"qrv".contains(*letter))
}

#[must_use]
fn detect_flags(user_cargo_args: &[String]) -> DetectedFlags {
    let mut flags = DetectedFlags {
        scope: ScopeFlags {
            has_package: false,
            has_workspace: false,
            has_manifest_path: false,
        },
        feature_selection: FeatureSelectionFlags {
            has_all_features: false,
            has_features: false,
            has_no_default_features: false,
        },
        has_no_deps: false,
        has_target_selection: false,
    };

    for arg in user_cargo_args {
        match short_option(arg) {
            Some('p') => flags.scope.has_package = true,
            Some('m') => flags.scope.has_manifest_path = true,
            Some('F') => flags.feature_selection.has_features = true,
            _ => {}
        }
        match arg.as_str() {
            "--package" => {
                flags.scope.has_package = true;
            }
            "--manifest-path" => {
                flags.scope.has_manifest_path = true;
            }
            "--workspace" => {
                flags.scope.has_workspace = true;
            }
            "--no-deps" => {
                flags.has_no_deps = true;
            }
            "--all-targets" | "--lib" | "--bins" | "--tests" | "--benches" | "--examples"
            | "--targets" | "--bin" | "--test" | "--bench" | "--example" => {
                flags.has_target_selection = true;
            }
            "--all-features" => {
                flags.feature_selection.has_all_features = true;
            }
            "--features" => {
                flags.feature_selection.has_features = true;
            }
            "--no-default-features" => {
                flags.feature_selection.has_no_default_features = true;
            }
            _ => {
                if arg.starts_with("--package=") {
                    flags.scope.has_package = true;
                }
                if arg.starts_with("--manifest-path=") {
                    flags.scope.has_manifest_path = true;
                }
                if arg.starts_with("--bin=")
                    || arg.starts_with("--test=")
                    || arg.starts_with("--bench=")
                    || arg.starts_with("--example=")
                {
                    flags.has_target_selection = true;
                }
                if arg.starts_with("--features=") {
                    flags.feature_selection.has_features = true;
                }
            }
        }
    }

    flags
}

#[must_use]
fn strip_workspace_if_contradictory(
    user_cargo_args: Vec<String>,
    flags: DetectedFlags,
) -> Vec<String> {
    if flags.scope.has_package {
        return user_cargo_args
            .into_iter()
            .filter(|arg| arg != "--workspace")
            .collect::<Vec<_>>();
    }

    user_cargo_args
}

#[must_use]
fn build_cargo_clippy_args(
    cargo_args: Vec<String>,
    user_cargo_args: Vec<String>,
    flags: DetectedFlags,
    is_workspace_root: bool,
) -> Vec<String> {
    let mut cargo_clippy_args = Vec::new();
    cargo_clippy_args.extend(cargo_args);

    if is_workspace_root
        && !flags.scope.has_package
        && !flags.scope.has_manifest_path
        && !flags.scope.has_workspace
    {
        cargo_clippy_args.push("--workspace".to_string());
    }

    if !flags.has_target_selection {
        cargo_clippy_args.push("--all-targets".to_string());
    }

    if !flags.has_no_deps {
        cargo_clippy_args.push("--no-deps".to_string());
    }

    if !flags.feature_selection.has_all_features
        && !flags.feature_selection.has_features
        && !flags.feature_selection.has_no_default_features
    {
        cargo_clippy_args.push("--all-features".to_string());
    }

    cargo_clippy_args.extend(user_cargo_args);
    cargo_clippy_args
}

/// Invoke `cargo clippy` with repo defaults.
///
/// This is the core of the wrapper.
///
/// The wrapper is used in two important modes:
///
/// - **Direct invocation** via the `cargo lint` alias (see `.cargo/config.toml`).
///   Here the current working directory is often the workspace root and users
///   typically expect to lint the entire workspace unless they pass `-p`.
/// - **Feature-matrix invocation** via `cargo fc` (`cargo-feature-combinations`).
///   In that case the tool:
///
///   - consumes `-p/--package` itself to choose which packages to iterate
///   - runs the underlying cargo command with `current_dir` set to the selected
///     package directory
///   - does not forward `-p/--package` to the underlying cargo invocation
///
///   So this wrapper must work correctly even when it is called without `-p`.
///
/// ## Defaults and rationale
///
/// - **`--no-deps`**: always enabled (unless the user passed it) so that dependency
///   crates do not produce clippy diagnostics. We still compile dependencies, but we
///   avoid turning dependency lints into hard errors when we enforce `-D clippy::...`.
///
/// - **`--all-targets`**: enabled by default so we lint library, binaries, tests,
///   benches, and examples. If the user *already selected specific targets*
///   (`--lib`, `--bin`, `--tests`, etc.), we do not add `--all-targets`.
///
/// - **`--all-features`**: enabled by default unless the user already provided an
///   explicit feature selection (`--all-features`, `--features`, `-F`, or
///   `--no-default-features`). This keeps `cargo lint` useful without requiring
///   explicit feature flags.
///
/// - **`--workspace`**: only enabled by default when running from the workspace root
///   and the user did not specify a narrower scope (`-p`, `--manifest-path`, or
///   `--workspace`). When running inside a package directory (as `cargo fc` does),
///   we *do not* force `--workspace`.
///
/// # Errors
///
/// Returns an error if spawning or waiting on the `cargo clippy` process fails.
fn run_cargo_clippy(
    cargo_args: Vec<String>,
    args: Vec<String>,
) -> Result<std::process::ExitStatus, std::io::Error> {
    let (user_cargo_args, user_clippy_args) = split_args_on_double_dash(args);

    let is_workspace_root =
        std::env::current_dir().is_ok_and(|current_dir| is_workspace_root(&current_dir));

    let flags = detect_flags(&user_cargo_args);

    let user_cargo_args = strip_workspace_if_contradictory(user_cargo_args, flags);

    let cargo_clippy_args =
        build_cargo_clippy_args(cargo_args, user_cargo_args, flags, is_workspace_root);

    // Spawn the build driver named by `CARGO_DRIVER` instead of a hardcoded
    // `cargo`, falling back to `cargo` when unset. This lets the caller run the
    // inner clippy through a wrapper such as `cargo-zigbuild` (or `cross`) so
    // native-C dependencies cross-compile for a non-host `--target` — which is
    // already present in `cargo_clippy_args`, so the driver picks it up. The
    // mechanism is generic: a caller like `cargo fc` sets this env var to the
    // driver it selected, but clippy-shim needs no knowledge of the caller.
    let driver = std::env::var_os("CARGO_DRIVER")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "cargo".into());

    let mut command = std::process::Command::new(driver);
    // A `cargo lint` alias reaches this process through `cargo run`, which gives the binary it
    // runs its own package's variables.
    // A cargo started from a shell never sees them, and cargo reruns a build script whenever a
    // variable it watches differs from its last build: `ring` watches `CARGO_MANIFEST_DIR` and
    // `CARGO_PKG_*`, and every crate above it recompiles after it.
    // Removing them lets the inner clippy share artifacts with an ordinary `cargo check`
    // instead of invalidating them on every switch.
    for (name, _) in std::env::vars_os() {
        if is_package_variable(&name) {
            command.env_remove(name);
        }
    }
    command.arg("clippy");
    command.args(cargo_clippy_args);
    command.arg("--");
    command.args(user_clippy_args);

    command.status()
}

/// Reports whether `name` is one of the variables cargo sets for a single package.
///
/// Cargo gives these to the build scripts and binaries of the package it is building or
/// running, and sets them again for every unit a nested cargo builds, so inheriting them only
/// ever changes what the nested cargo's build scripts see.
fn is_package_variable(name: &OsStr) -> bool {
    const PACKAGE_VARIABLES: &[&str] = &[
        "CARGO_MANIFEST_DIR",
        "CARGO_MANIFEST_PATH",
        "CARGO_MANIFEST_LINKS",
        "CARGO_CRATE_NAME",
        "CARGO_BIN_NAME",
        "CARGO_PRIMARY_PACKAGE",
        "CARGO_TARGET_TMPDIR",
        "OUT_DIR",
    ];
    let Some(name) = name.to_str() else {
        return false;
    };
    name.starts_with("CARGO_PKG_") || PACKAGE_VARIABLES.contains(&name)
}

fn usage(program_name: &str) {
    eprintln!("Usage:");
    eprintln!("  {program_name} lint [cargo clippy args] [-- clippy args]");
    eprintln!("  {program_name} fixit [cargo clippy args] [-- clippy args]");
}

fn run_from_string_args(mut args_iter: impl Iterator<Item = String>) -> ExitCode {
    let program_name = args_iter
        .next()
        .unwrap_or_else(|| "clippy-wrapper".to_string());

    let Some(subcommand) = args_iter.next() else {
        usage(&program_name);
        return ExitCode::from(2);
    };

    let remaining_args: Vec<String> = args_iter.collect();

    let (cargo_args, args) = match subcommand.as_str() {
        "lint" => (Vec::new(), remaining_args),
        "fixit" => (
            vec![
                "--fix".to_string(),
                "--allow-dirty".to_string(),
                "--allow-staged".to_string(),
            ],
            remaining_args,
        ),
        "-h" | "--help" | "help" => {
            usage(&program_name);
            return ExitCode::from(0);
        }
        _ => {
            eprintln!("unknown subcommand: {subcommand}");
            usage(&program_name);
            return ExitCode::from(2);
        }
    };

    let status = match run_cargo_clippy(cargo_args, args) {
        Ok(status) => status,
        Err(err) => {
            eprintln!("failed to run cargo clippy: {err}");
            return ExitCode::from(1);
        }
    };

    if status.success() {
        return ExitCode::SUCCESS;
    }

    ExitCode::from(exit_code_from_status(status))
}

/// Library entry point for the `clippy-shim` command.
///
/// Accepts the full argument vector including `argv[0]`.
///
/// ```no_run
/// # use std::process::ExitCode;
/// let code: ExitCode = clippy_shim::run(["clippy-shim", "lint", "--", "-Aclippy::all"]);
/// # let _ = code;
/// ```
///
/// ```no_run
/// # use std::process::ExitCode;
/// let argv: Vec<String> = vec!["clippy-shim".into(), "fixit".into()];
/// let code: ExitCode = clippy_shim::run(argv);
/// # let _ = code;
/// ```
///
/// ```no_run
/// # use std::process::ExitCode;
/// let argv: &[&str] = &["clippy-shim", "lint", "-p", "my_crate"];
/// let code: ExitCode = clippy_shim::run(argv.iter().copied());
/// # let _ = code;
/// ```
pub fn run<I, S>(argv: I) -> ExitCode
where
    I: IntoIterator<Item = S>,
    S: Arg,
{
    run_from_string_args(
        argv.into_iter()
            .map(|arg| arg.as_os_str().to_string_lossy().into_owned()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(args: &[String], needle: &str) -> usize {
        args.iter().filter(|arg| arg.as_str() == needle).count()
    }

    /// `cargo run` hands the wrapper its own package's variables, which must not reach the inner
    /// cargo, while the driver selection and general cargo configuration must.
    #[test]
    fn package_variables_are_recognized() {
        for name in [
            "CARGO_MANIFEST_DIR",
            "CARGO_MANIFEST_PATH",
            "CARGO_PKG_NAME",
            "CARGO_PKG_VERSION_MAJOR",
            "CARGO_CRATE_NAME",
            "OUT_DIR",
        ] {
            assert!(is_package_variable(OsStr::new(name)), "{name}");
        }
        for name in [
            "CARGO",
            "CARGO_DRIVER",
            "CARGO_HOME",
            "CARGO_TARGET_DIR",
            "CARGO_INCREMENTAL",
            "RUSTFLAGS",
        ] {
            assert!(!is_package_variable(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn split_args_without_double_dash() {
        let (cargo, clippy) = split_args_on_double_dash(vec!["--workspace".to_string()]);
        assert_eq!(cargo, vec!["--workspace".to_string()]);
        assert_eq!(clippy, Vec::<String>::new());
    }

    #[test]
    fn split_args_with_double_dash() {
        let (cargo, clippy) = split_args_on_double_dash(vec![
            "--workspace".to_string(),
            "--".to_string(),
            "-Aclippy::all".to_string(),
        ]);
        assert_eq!(cargo, vec!["--workspace".to_string()]);
        assert_eq!(clippy, vec!["-Aclippy::all".to_string()]);
    }

    #[test]
    fn detect_flags_recognizes_package_and_manifest_path() {
        let args = vec![
            "-p".to_string(),
            "foo".to_string(),
            "--manifest-path=bar/Cargo.toml".to_string(),
        ];
        let flags = detect_flags(&args);
        assert!(flags.scope.has_package);
        assert!(flags.scope.has_manifest_path);
    }

    #[test]
    fn strip_workspace_when_package_is_present() {
        let args = vec!["--workspace".to_string(), "-p".to_string(), "x".to_string()];
        let flags = detect_flags(&args);
        let stripped = strip_workspace_if_contradictory(args, flags);
        assert_eq!(count(&stripped, "--workspace"), 0);
    }

    /// A manifest path names the workspace, so it does not narrow an explicit `--workspace`.
    #[test]
    fn keeps_workspace_when_manifest_path_is_present() {
        let args = vec![
            "--workspace".to_string(),
            "--manifest-path=bar/Cargo.toml".to_string(),
        ];
        let flags = detect_flags(&args);
        let stripped = strip_workspace_if_contradictory(args, flags);
        assert_eq!(count(&stripped, "--workspace"), 1);
    }

    #[test]
    fn a_selected_package_is_not_widened_to_the_workspace() {
        for user_args in [
            &["--package", "foo"][..],
            &["-pfoo"],
            &["-rp", "foo"],
            &["--manifest-path=bar/Cargo.toml"],
            &["-m", "bar/Cargo.toml"],
        ] {
            let user_args: Vec<String> = user_args.iter().map(ToString::to_string).collect();
            let flags = detect_flags(&user_args);
            let out = build_cargo_clippy_args(Vec::new(), user_args, flags, true);
            assert_eq!(count(&out, "--workspace"), 0, "{out:?}");
        }
    }

    #[test]
    fn asks_cargo_for_the_workspace_root() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(is_workspace_root(root));
        assert!(!is_workspace_root(&root.join("src")));
    }

    #[test]
    fn crash_status_is_a_failure() {
        // 0xC0000005, an access violation on Windows.
        assert_eq!(exit_code_from_i32(-1_073_741_819), 255);
    }

    #[test]
    fn build_defaults_for_workspace_root() {
        let user_args = Vec::<String>::new();
        let flags = detect_flags(&user_args);
        let out = build_cargo_clippy_args(Vec::new(), user_args, flags, true);

        assert!(out.iter().any(|a| a == "--workspace"));
        assert!(out.iter().any(|a| a == "--all-targets"));
        assert!(out.iter().any(|a| a == "--no-deps"));
        assert!(out.iter().any(|a| a == "--all-features"));
    }

    #[test]
    fn does_not_force_workspace_outside_root() {
        let user_args = Vec::<String>::new();
        let flags = detect_flags(&user_args);
        let out = build_cargo_clippy_args(Vec::new(), user_args, flags, false);
        assert!(!out.iter().any(|a| a == "--workspace"));
    }

    #[test]
    fn does_not_duplicate_no_deps_if_user_provided_it() {
        let user_args = vec!["--no-deps".to_string()];
        let flags = detect_flags(&user_args);
        let out = build_cargo_clippy_args(Vec::new(), user_args, flags, true);
        assert_eq!(count(&out, "--no-deps"), 1);
    }

    #[test]
    fn does_not_add_all_targets_if_user_selected_target() {
        let user_args = vec!["--lib".to_string()];
        let flags = detect_flags(&user_args);
        let out = build_cargo_clippy_args(Vec::new(), user_args, flags, true);
        assert_eq!(count(&out, "--all-targets"), 0);
    }

    #[test]
    fn does_not_add_all_features_if_user_selected_features() {
        for user_args in [
            &["--features", "foo"][..],
            &["-F", "foo"],
            &["-Ffoo"],
            &["-qF", "foo"],
        ] {
            let user_args: Vec<String> = user_args.iter().map(ToString::to_string).collect();
            let flags = detect_flags(&user_args);
            let out = build_cargo_clippy_args(Vec::new(), user_args, flags, true);
            assert_eq!(count(&out, "--all-features"), 0, "{out:?}");
        }
    }
}
