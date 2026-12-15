//! The shell integration scripts, and how a shell is started with them.
//!
//! **The person's own rc is never replaced.** zsh gets a `ZDOTDIR` shim that
//! sources the real `.zshenv`, `.zprofile` and `.zshrc` and then the
//! integration; bash gets an `--rcfile` that sources `~/.bashrc` first; fish
//! gets its init command. A shell forge does not know starts with no
//! integration, and the classifier says `heuristic`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The zsh integration: `precmd` closes the previous command and opens the
/// prompt, `preexec` opens the command.
pub const ZSH: &str = r#"
_forge_cmd_running=0
_forge_precmd() {
  local ret=$?
  if (( _forge_cmd_running )); then
    printf '\033]133;D;%s\007' "$ret"
    _forge_cmd_running=0
  fi
  printf '\033]133;A\007\033]133;B\007'
}
_forge_preexec() {
  _forge_cmd_running=1
  printf '\033]133;C\007'
}
precmd_functions+=(_forge_precmd)
preexec_functions+=(_forge_preexec)
"#;

/// The bash integration: `PROMPT_COMMAND` closes the previous command and
/// opens the prompt, a `DEBUG` trap opens the command.
///
/// Bash 3.2 (macOS) has no `PS0`, so the trap is the only pre-exec hook, and
/// it fires for the prompt's own commands too. Two guards keep the marks
/// honest: the trap hands `$?` back so `_forge_prompt` reads the command's
/// real status, and `_forge_in_prompt` plus the `$BASH_COMMAND` match keep the
/// prompt's commands from being announced as the person's.
pub const BASH: &str = r#"
_forge_cmd_running=
_forge_in_prompt=
_forge_status=0
_forge_prompt() {
  local ret=$_forge_status
  if [ -n "$_forge_cmd_running" ]; then
    printf '\033]133;D;%s\007' "$ret"
    _forge_cmd_running=
  fi
  printf '\033]133;A\007\033]133;B\007'
  _forge_in_prompt=1
}
_forge_preexec() {
  _forge_status=$?
  if [ -n "$_forge_in_prompt" ]; then
    return 0
  fi
  case "$BASH_COMMAND" in
    _forge_prompt) return 0 ;;
  esac
  if [ -z "$_forge_cmd_running" ]; then
    _forge_cmd_running=1
    printf '\033]133;C\007'
  fi
  return 0
}
PROMPT_COMMAND="_forge_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND};_forge_in_prompt="
trap '_forge_preexec' DEBUG
"#;

/// The fish integration: the `fish_prompt` and `fish_preexec` events.
pub const FISH: &str = r"
function _forge_prompt --on-event fish_prompt
  set -l ret $status
  if set -q _forge_cmd_running
    printf '\033]133;D;%s\007' $ret
    set -e _forge_cmd_running
  end
  printf '\033]133;A\007\033]133;B\007'
end
function _forge_preexec --on-event fish_preexec
  set -g _forge_cmd_running 1
  printf '\033]133;C\007'
end
";

/// How one shell is started, and the shim directory it needs.
#[derive(Debug)]
pub struct ShellPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    /// The shim directory, removed when the terminal drops.
    pub shim: Option<PathBuf>,
}

/// Whether `path` is an existing regular file with an execute bit.
pub(crate) fn executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

/// Whether `/bin/sh` is available to start the sudo-clear wrapper.
pub(crate) fn sh_available() -> bool {
    executable_file(Path::new("/bin/sh"))
}

/// The line the sudo-clear helper writes on the answer FIFO once it has
/// opened both FIFOs, before it starts reading requests.
pub(crate) const SUDO_CLEAR_READY: &str = "--forge-clear-ready--";

/// The `/bin/sh -c` wrapper that starts the real shell under a background
/// sudo-clear helper.
///
/// **Why a wrapper.** macOS sudo keys its tty timestamp on the tty device,
/// the calling session id and the session leader's start time, so a
/// `sudo -k` from the server's own session cannot clear the seat's cached
/// approval. `/bin/sh` is the session leader that alacritty's forked child
/// starts (it already called `setsid` and took the controlling terminal),
/// forks a helper in that same session, and `exec`s the real shell with the
/// same pid, arguments and environment. The wrapper saves the terminal's
/// own stdin (the PTY slave) on fd 9 before the fork (`exec 9<&0` before the
/// subshell and `exec 9<&-` in the parent after it), so the helper inherits
/// fd 9; the helper opens the request FIFO for reading and the answer FIFO
/// for writing, announces readiness on the answer FIFO
/// ([`SUDO_CLEAR_READY`]), and runs each requested `sudo -k` reading stdin
/// from that saved descriptor (`<&9`) with stdout discarded, sending back the
/// nonce, the exit status, its stderr and a sentinel bound to the request's
/// nonce.
///
/// `$1` is the request FIFO, `$2` the answer FIFO, and the rest is the real
/// shell's argv. The environment passes through unchanged and the wrapper
/// adds no variable: the helper reads `$1` and `$2` positionally into
/// `_forge_`-prefixed variables, while the parent assigns none of the seat's
/// own names (for example `req`, `ack` or `orig_shlvl`, ordinary names the
/// seat env may carry), then shifts the positional parameters and `exec`s
/// the real shell.
///
/// The wrapper keeps a duplicate of the terminal's own stdin on fd 9 rather
/// than opening `/dev/tty`: on macOS an fd opened through `/dev/tty` reports
/// `/dev/tty` as its tty name and the clone device as its rdev, so sudo's
/// tty-keyed record would not match the seat terminal's. The saved fd names
/// the same slave device the shell itself runs on.
pub(crate) const SUDO_CLEAR_WRAPPER: &str = r#"
exec 9<&0
(
  trap '' INT QUIT TSTP PIPE
  exec </dev/null >/dev/null 2>/dev/null
  _forge_req=$1
  _forge_ack=$2
  exec 3<"$_forge_req" 4>"$_forge_ack"
  printf '%s\n' '--forge-clear-ready--' >&4
  while IFS= read -r _forge_line <&3; do
    _forge_nonce=${_forge_line%% *}
    _forge_program=${_forge_line#* }
    _forge_err=$("$_forge_program" -k <&9 2>&1 >/dev/null)
    _forge_status=$?
    printf '%s\n' "$_forge_nonce" >&4
    printf '%s\n' "$_forge_status" >&4
    if [ -n "$_forge_err" ]; then printf '%s\n' "$_forge_err" >&4; fi
    printf '%s\n' "--forge-clear-end--$_forge_nonce" >&4
  done
) &
exec 9<&-
shift 2
exec "$@"
"#;

/// The `/bin/sh -c` program and argv that starts `plan` under the
/// [`SUDO_CLEAR_WRAPPER`] with `req` and `ack` as the helper's FIFOs.
pub(crate) fn wrapped_sudo_clear(
    plan: &ShellPlan,
    req: &Path,
    ack: &Path,
) -> (String, Vec<String>) {
    let mut args = vec![
        "-c".to_owned(),
        SUDO_CLEAR_WRAPPER.to_owned(),
        "forge-shell".to_owned(),
        req.display().to_string(),
        ack.display().to_string(),
        plan.program.clone(),
    ];
    args.extend(plan.args.iter().cloned());
    ("/bin/sh".to_owned(), args)
}

impl ShellPlan {
    /// Remove the shim directory, if one was made.
    pub fn cleanup(&self) {
        if let Some(shim) = &self.shim {
            let _ = std::fs::remove_dir_all(shim);
        }
    }
}

/// Build the command for `shell`, with the integration its name supports.
///
/// `env` is the seat's environment; the plan adds only what the integration
/// needs. A shell whose name is not zsh, bash or fish starts with no
/// integration.
pub fn plan<S: std::hash::BuildHasher>(shell: &str, env: &HashMap<String, String, S>) -> ShellPlan {
    let name = Path::new(shell).file_name().and_then(|name| name.to_str()).unwrap_or(shell);
    match name {
        "zsh" => zsh_plan(shell, env),
        "bash" => bash_plan(shell, env),
        "fish" => fish_plan(shell, env),
        _ => ShellPlan {
            program: shell.to_owned(),
            args: vec!["-l".to_owned()],
            env: clone_env(env),
            shim: None,
        },
    }
}

fn zsh_plan<S: std::hash::BuildHasher>(shell: &str, env: &HashMap<String, String, S>) -> ShellPlan {
    let real = env
        .get("ZDOTDIR")
        .cloned()
        .or_else(|| env.get("HOME").cloned())
        .unwrap_or_else(|| "/".to_owned());
    let Some(shim) = make_shim("zsh") else {
        return ShellPlan {
            program: shell.to_owned(),
            args: vec!["-l".to_owned()],
            env: clone_env(env),
            shim: None,
        };
    };
    // **zsh reads .zshenv from ZDOTDIR for every invocation**, before the
    // profile and rc, so the shim has to forward the person's own or their
    // environment is silently dropped.
    let zshenv = format!("if [ -f \"{real}/.zshenv\" ]; then source \"{real}/.zshenv\"; fi\n");
    let zshrc = format!("if [ -f \"{real}/.zshrc\" ]; then source \"{real}/.zshrc\"; fi\n{ZSH}");
    let zprofile =
        format!("if [ -f \"{real}/.zprofile\" ]; then source \"{real}/.zprofile\"; fi\n");
    let zshenv_path = shim.join(".zshenv");
    let zshrc_path = shim.join(".zshrc");
    let zprofile_path = shim.join(".zprofile");
    for (path, body) in
        [(&zshenv_path, &zshenv), (&zshrc_path, &zshrc), (&zprofile_path, &zprofile)]
    {
        if let Err(error) = std::fs::write(path, body) {
            warn_unavailable("zsh", path, &error);
            let _ = std::fs::remove_dir_all(&shim);
            return ShellPlan {
                program: shell.to_owned(),
                args: vec!["-l".to_owned()],
                env: clone_env(env),
                shim: None,
            };
        }
    }
    let mut env = clone_env(env);
    env.insert("ZDOTDIR".to_owned(), shim.display().to_string());
    env.insert("FORGE_REAL_ZDOTDIR".to_owned(), real);
    ShellPlan { program: shell.to_owned(), args: vec!["-l".to_owned()], env, shim: Some(shim) }
}

fn bash_plan<S: std::hash::BuildHasher>(
    shell: &str,
    env: &HashMap<String, String, S>,
) -> ShellPlan {
    let home = env.get("HOME").cloned().unwrap_or_else(|| "/".to_owned());
    let Some(shim) = make_shim("bash") else {
        return ShellPlan {
            program: shell.to_owned(),
            args: vec!["-i".to_owned()],
            env: clone_env(env),
            shim: None,
        };
    };
    let rc = format!("if [ -f \"{home}/.bashrc\" ]; then source \"{home}/.bashrc\"; fi\n{BASH}");
    let rcfile = shim.join("bashrc");
    if let Err(error) = std::fs::write(&rcfile, rc) {
        warn_unavailable("bash", &rcfile, &error);
        let _ = std::fs::remove_dir_all(&shim);
        return ShellPlan {
            program: shell.to_owned(),
            args: vec!["-i".to_owned()],
            env: clone_env(env),
            shim: None,
        };
    }
    // **Not `-l`.** bash 3.2 ignores `--rcfile` in a login shell, which would
    // silently cost the marks the terminal__wait exactness rests on; the
    // rcfile sources the person's `~/.bashrc`, so their aliases still load.
    ShellPlan {
        program: shell.to_owned(),
        args: vec!["--rcfile".to_owned(), rcfile.display().to_string(), "-i".to_owned()],
        env: clone_env(env),
        shim: Some(shim),
    }
}

fn fish_plan<S: std::hash::BuildHasher>(
    shell: &str,
    env: &HashMap<String, String, S>,
) -> ShellPlan {
    let Some(shim) = make_shim("fish") else {
        return ShellPlan {
            program: shell.to_owned(),
            args: vec!["-l".to_owned()],
            env: clone_env(env),
            shim: None,
        };
    };
    let script = shim.join("integration.fish");
    if let Err(error) = std::fs::write(&script, FISH) {
        warn_unavailable("fish", &script, &error);
        let _ = std::fs::remove_dir_all(&shim);
        return ShellPlan {
            program: shell.to_owned(),
            args: vec!["-l".to_owned()],
            env: clone_env(env),
            shim: None,
        };
    }
    ShellPlan {
        program: shell.to_owned(),
        args: vec!["-l".to_owned(), "-C".to_owned(), format!("source {}", script.display())],
        env: clone_env(env),
        shim: Some(shim),
    }
}

/// The environment the shell starts with: the seat's own, plus what the PTY's
/// terminal type answers to. The seat's env carries forge's launch terminal's
/// `TERM`, which is not what this shell is attached to.
fn clone_env<S: std::hash::BuildHasher>(
    env: &HashMap<String, String, S>,
) -> HashMap<String, String> {
    let mut env: HashMap<String, String> =
        env.iter().map(|(key, value)| (key.clone(), value.clone())).collect();
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
    env
}

/// A fresh shim directory under the system temp dir.
fn make_shim(shell: &str) -> Option<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir =
        std::env::temp_dir().join(format!("forge-terminal-{shell}-{}-{nanos}", std::process::id()));
    if let Err(error) = std::fs::create_dir_all(&dir) {
        warn_unavailable(shell, &dir, &error);
        return None;
    }
    Some(dir)
}

/// **A missing integration is said, not discovered later as a password
/// prompt.** Without the marks the shell falls back to the heuristic, which
/// is forge's own problem to know about.
fn warn_unavailable(shell: &str, path: &Path, error: &std::io::Error) {
    tracing::warn!(
        event_name = "terminal_integration_unavailable",
        shell,
        path = %path.display(),
        %error,
        "the shell integration could not be written; the terminal starts without OSC 133 marks"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> HashMap<String, String> {
        let mut env = HashMap::new();
        env.insert("HOME".to_owned(), "/home/person".to_owned());
        env
    }

    /// zsh starts as a login shell with a `ZDOTDIR` shim, and the shim
    /// sources the person's own `.zshrc` before the integration.
    #[test]
    fn zsh_gets_a_zdotdir_shim_that_keeps_the_persons_rc() {
        let plan = plan("/bin/zsh", &env());
        assert_eq!(plan.program, "/bin/zsh");
        assert_eq!(plan.args, ["-l"]);
        let shim = plan.shim.as_ref().expect("a shim");
        assert_eq!(plan.env.get("ZDOTDIR"), Some(&shim.display().to_string()));
        assert_eq!(plan.env.get("FORGE_REAL_ZDOTDIR"), Some(&"/home/person".to_owned()));
        assert_eq!(plan.env.get("TERM").map(String::as_str), Some("xterm-256color"));
        assert_eq!(plan.env.get("COLORTERM").map(String::as_str), Some("truecolor"));
        let zshenv = std::fs::read_to_string(shim.join(".zshenv")).expect("a .zshenv");
        assert!(
            zshenv.contains("source \"/home/person/.zshenv\""),
            "the person's env file is sourced, as zsh always reads it"
        );
        let zshrc = std::fs::read_to_string(shim.join(".zshrc")).expect("a .zshrc");
        assert!(zshrc.contains("source \"/home/person/.zshrc\""), "the person's rc is sourced");
        assert!(zshrc.contains("133;D"), "and the integration follows it");
        plan.cleanup();
        assert!(!shim.exists(), "the shim is removed");
    }

    /// bash starts with `--rcfile`, and the rcfile sources `~/.bashrc` first.
    #[test]
    fn bash_gets_an_rcfile_that_keeps_the_persons_rc() {
        let plan = plan("/bin/bash", &env());
        assert_eq!(plan.program, "/bin/bash");
        assert_eq!(plan.args[0], "--rcfile");
        assert_eq!(plan.args[2], "-i");
        let rcfile = PathBuf::from(&plan.args[1]);
        let rc = std::fs::read_to_string(&rcfile).expect("an rcfile");
        assert!(rc.contains("source \"/home/person/.bashrc\""), "the person's rc is sourced");
        assert!(rc.contains("133;D"), "and the integration follows it");
        plan.cleanup();
    }

    /// fish gets its init command, which sources the integration.
    #[test]
    fn fish_gets_an_init_command() {
        let plan = plan("/opt/homebrew/bin/fish", &env());
        assert_eq!(plan.program, "/opt/homebrew/bin/fish");
        assert_eq!(plan.args[0], "-l", "a login shell, so the person's config ran");
        assert_eq!(plan.args[1], "-C");
        assert!(plan.args[2].starts_with("source "), "{}", plan.args[2]);
        plan.cleanup();
    }

    /// A shell forge does not know starts with no integration, so the
    /// classifier falls back rather than pretending.
    #[test]
    fn an_unknown_shell_gets_no_integration() {
        let plan = plan("/bin/sh", &env());
        assert!(plan.shim.is_none());
        assert_eq!(plan.args, ["-l"]);
    }

    /// The wrapper announces the helper's readiness on the answer FIFO
    /// after opening both FIFOs and before its request loop, so a request
    /// made right after spawn waits for the helper instead of reading an
    /// empty FIFO as a closed helper.
    #[test]
    fn the_wrapper_announces_helper_readiness_on_the_answer_fifo() {
        let ready_line = format!("printf '%s\\n' '{SUDO_CLEAR_READY}' >&4");
        let ack_open = SUDO_CLEAR_WRAPPER.find("4>\"$_forge_ack\"").expect("ack opened");
        let ready = SUDO_CLEAR_WRAPPER.find(&ready_line).expect("ready line printed");
        let loop_start = SUDO_CLEAR_WRAPPER.find("while IFS= read -r").expect("request loop");
        assert!(ack_open < ready, "the answer FIFO is open before the ready line");
        assert!(ready < loop_start, "the ready line precedes the request loop");
    }

    /// **The wrapper's helper detaches fds 0-2 and the parent closes its
    /// fd 9 copy after the fork**, pinned as exact lines. The helper
    /// deliberately keeps its inherited fd 9, a duplicate of the PTY slave
    /// inherited from stdin (the slave is opened read-write, so fd 9 is too),
    /// so `sudo -k <&9` runs on the terminal's own tty as its stdin; the
    /// helper can still hold the terminal's slave side while it lives.
    #[test]
    fn the_wrapper_pins_the_helper_stdio_detachment() {
        let lines: Vec<&str> = SUDO_CLEAR_WRAPPER.lines().map(str::trim).collect();
        let position = |wanted: &str| {
            lines
                .iter()
                .position(|line| *line == wanted)
                .unwrap_or_else(|| panic!("the wrapper carries the line {wanted:?}"))
        };
        let save_stdin = position("exec 9<&0");
        let subshell = position("(");
        let trap = position("trap '' INT QUIT TSTP PIPE");
        let detach = position("exec </dev/null >/dev/null 2>/dev/null");
        let open_fifos = position("exec 3<\"$_forge_req\" 4>\"$_forge_ack\"");
        let close_subshell = position(") &");
        let close_stdin = position("exec 9<&-");
        assert!(save_stdin < subshell, "fd 9 is saved before the helper forks");
        assert!(subshell < trap && trap < detach, "the helper traps before detaching");
        assert!(detach < open_fifos, "stdio is detached before the FIFOs open");
        assert!(open_fifos < close_subshell, "the FIFOs open inside the helper subshell");
        assert!(close_subshell < close_stdin, "the parent closes fd 9 after the fork");
    }

    /// **An unopenable request FIFO leaves the wrapper's stderr empty**: the
    /// helper's redirect failure is swallowed by its own stdio detachment
    /// rather than leaking to the terminal or a parent's captured stderr.
    #[test]
    fn the_wrapper_keeps_an_unopenable_request_error_off_stderr() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_req = dir.path().join("missing-req");
        let ack = dir.path().join("ack");
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(SUDO_CLEAR_WRAPPER)
            .arg("forge-shell")
            .arg(missing_req.display().to_string())
            .arg(ack.display().to_string())
            .arg("/bin/sh")
            .arg("-c")
            .arg("exit 0")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run the wrapper");
        assert!(output.status.success(), "the wrapper and real shell exited cleanly");
        assert!(
            output.stderr.is_empty(),
            "the helper's error stayed off stderr: {:?}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stdout.is_empty(),
            "the helper wrote nothing to stdout: {:?}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    /// The `/bin/sh` probe needs an executable regular file: missing paths,
    /// plain files, and directories with execute bits are all refused.
    #[test]
    fn the_sh_probe_requires_an_executable_regular_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing");
        assert!(!executable_file(&missing));
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "#!/bin/sh\n").expect("write");
        let mut perms = std::fs::metadata(&plain).expect("metadata").permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&plain, perms.clone()).expect("chmod");
        assert!(!executable_file(&plain));
        perms.set_mode(0o755);
        std::fs::set_permissions(&plain, perms).expect("chmod");
        assert!(executable_file(&plain));
        let directory = dir.path().join("directory");
        std::fs::create_dir_all(&directory).expect("mkdir");
        let mut perms = std::fs::metadata(&directory).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&directory, perms).expect("chmod");
        assert!(!executable_file(&directory));
        assert!(sh_available(), "the test host has /bin/sh");
    }
}
