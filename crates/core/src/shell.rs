//! Finding a shell to run.

use std::path::{Path, PathBuf};
use crate::i18n::t;

#[derive(Debug, Clone, Default)]
pub struct Shell {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Environment variables set for the shell on top of Wercode's own.
    pub env: Vec<(String, String)>,
}

impl Shell {
    fn stem(&self) -> String {
        self.program.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
    }

    /// True for PowerShell, the one built into Windows or the new one.
    pub fn is_powershell(&self) -> bool {
        matches!(self.stem().as_str(), "pwsh" | "powershell")
    }
}

/// The line that opens `file`, already quoted for the shell, in `editor`:
/// the user's `VISUAL` or `EDITOR`, a program and its arguments. A program
/// path with spaces and no quotes gets them. PowerShell runs a quoted
/// program only after `&`: a line that starts with a string is an
/// expression to it, and the file name after it a mistake.
pub fn editor_line(editor: &str, file: &str, powershell: bool) -> String {
    let editor = editor.trim();
    let program = if editor.contains(' ') && Path::new(editor).is_file() {
        format!("\"{editor}\"")
    } else {
        editor.to_string()
    };
    let call = if powershell && program.starts_with(['"', '\'']) { "& " } else { "" };
    format!("{call}{program} {file}")
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// Resolves the `shell` setting. "auto" picks the best shell on this machine.
pub fn resolve(setting: &str, extra_args: &[String]) -> Shell {
    if setting != "auto" && !setting.is_empty() {
        let p = Path::new(setting);
        let program = if p.is_file() {
            p.to_path_buf()
        } else {
            find_in_path(setting).unwrap_or_else(|| p.to_path_buf())
        };
        return Shell { program, args: extra_args.to_vec(), ..Shell::default() };
    }
    let mut shell = auto();
    shell.args.extend(extra_args.iter().cloned());
    shell
}

/// A shell found on this machine: what to call it, and the value for the
/// `shell` setting that selects it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: &'static str,
    pub setting: String,
}

/// The shells the settings screen offers, in the order they are tried.
pub fn available() -> Vec<Found> {
    let mut found = Vec::new();
    let mut add = |name: &'static str, program: Option<PathBuf>| {
        if let Some(program) = program {
            let setting = program.to_string_lossy().into_owned();
            if !found.iter().any(|f: &Found| f.setting == setting) {
                found.push(Found { name, setting });
            }
        }
    };
    if cfg!(windows) {
        add("PowerShell 7", find_in_path("pwsh.exe"));
        add("Windows PowerShell", find_in_path("powershell.exe"));
        add(t("Command Prompt"), find_in_path("cmd.exe"));
        // Git for Windows keeps bash out of PATH unless asked to add it.
        let git_bash = std::env::var_os("ProgramFiles")
            .map(|dir| PathBuf::from(dir).join("Git").join("bin").join("bash.exe"))
            .filter(|p| p.is_file());
        add("Git Bash", git_bash.or_else(|| find_in_path("bash.exe")));
        add("WSL", find_in_path("wsl.exe"));
    } else {
        add("bash", find_in_path("bash"));
        add("zsh", find_in_path("zsh"));
        add("fish", find_in_path("fish"));
        add("sh", find_in_path("sh"));
    }
    found
}

/// Wraps the user's prompt so PowerShell announces its directory (OSC 9;9)
/// every time it shows one, and where the prompt and each command begin and
/// end ([`crate::commands`]). Runs after the profile, so a custom prompt is
/// kept; it finds `$?` and `$LASTEXITCODE` as the command left them.
/// No double quotes inside: the text travels as one command-line argument.
const POWERSHELL_INTEGRATION: &str = "$Global:__wercode_prompt = $function:prompt; \
$Global:__wercode_ran = $false; \
function Global:prompt { \
$ok = $global:?; $code = $global:LASTEXITCODE; $osc = '' + [char]27 + ']'; $end = '' + [char]7; \
if ($Global:__wercode_ran) { $Global:__wercode_ran = $false; \
$n = if ($ok) { 0 } elseif ($code) { $code } else { 1 }; [Console]::Write($osc + '133;D;' + $n + $end) }; \
$l = $ExecutionContext.SessionState.Path.CurrentLocation; \
if ($l.Provider.Name -eq 'FileSystem') { \
[Console]::Write($osc + '9;9;' + $l.ProviderPath + $end) }; \
[Console]::Write($osc + '133;A' + $end); \
if (-not $ok) { Write-Error 'failed' -ErrorAction Ignore }; \
$text = & $Global:__wercode_prompt; \
$global:LASTEXITCODE = $code; \
if (-not $text) { $text = 'PS>' }; \
($text -join '') + $osc + '133;B' + $end }; \
if (Test-Path function:PSConsoleHostReadLine) { \
$Global:__wercode_readline = $function:PSConsoleHostReadLine; \
function Global:PSConsoleHostReadLine { \
$line = & $Global:__wercode_readline; \
if ($line -and $line.Trim()) { $Global:__wercode_ran = $true; [Console]::Write('' + [char]27 + ']133;C' + [char]7) }; \
$line } }";

/// Read by zsh in place of the user's `.zshenv`: puts the user's folder back,
/// reads their file, and adds hooks that mark the prompt and the commands.
/// The first hook runs before any of the user's and sees the exit code; the
/// one that marks the end of the prompt goes last, after those that make it.
const ZSHENV: &str = r#"# Written by Wercode; changes are lost.
if [[ -n "${WERCODE_ZDOTDIR+x}" ]]; then
  export ZDOTDIR="$WERCODE_ZDOTDIR"
  unset WERCODE_ZDOTDIR
else
  unset ZDOTDIR
fi
[[ -r "${ZDOTDIR:-$HOME}/.zshenv" ]] && source "${ZDOTDIR:-$HOME}/.zshenv"
if [[ -o interactive ]]; then
  __wercode_before() {
    print -n "\e]133;D;$?\a\e]133;A\a"
    precmd_functions=(${precmd_functions:#__wercode_after} __wercode_after)
  }
  __wercode_after() {
    [[ "$PS1" == *'133;B'* ]] || PS1="$PS1"$'%{\e]133;B\a%}'
  }
  __wercode_run() { print -n "\e]133;C\a" }
  precmd_functions=(__wercode_before $precmd_functions __wercode_after)
  preexec_functions=(__wercode_run $preexec_functions)
fi
"#;

/// The folder zsh is sent to for [`ZSHENV`]. `None` when it cannot be written.
fn zsh_folder() -> Option<PathBuf> {
    let dir = crate::config::data_dir()?.join("zsh");
    let file = dir.join(".zshenv");
    if std::fs::read(&file).ok().as_deref() != Some(ZSHENV.as_bytes()) {
        std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, ZSHENV)).ok()?;
    }
    Some(dir)
}

/// Adds what the shell needs to report its working directory and where its
/// commands begin and end, when we know how to ask and the user has not given
/// the shell a command of their own: PowerShell through its prompt function,
/// cmd through `PROMPT`, bash through `PROMPT_COMMAND` and `PS0`, zsh through
/// `ZDOTDIR`. fish marks its commands by itself. On macOS and Linux the system
/// says where any shell is, so there only the commands are asked for.
pub fn with_integration(mut shell: Shell) -> Shell {
    let is_powershell = shell.is_powershell();
    let has_command = shell.args.iter().any(|a| {
        let a = a.to_ascii_lowercase();
        ["-command", "-c", "-file", "-f", "-encodedcommand", "-e", "-ec", "-noexit"]
            .contains(&a.as_str())
    });
    if is_powershell && !has_command {
        shell.args.extend(["-NoExit".into(), "-Command".into(), POWERSHELL_INTEGRATION.into()]);
    }
    let own = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    match shell.stem().as_str() {
        "cmd" if cfg!(windows) => shell.env.push(("PROMPT".into(), cmd_prompt(own("PROMPT")))),
        "bash" | "sh" if !has_command => {
            shell.env.push(("PROMPT_COMMAND".into(), bash_prompt_command(own("PROMPT_COMMAND"), cfg!(windows))));
            shell.env.push(("PS0".into(), format!(r"\e]133;C\a{}", own("PS0").unwrap_or_default())));
        }
        "zsh" if !has_command => {
            if let Some(dir) = zsh_folder() {
                if let Some(own) = own("ZDOTDIR") {
                    shell.env.push(("WERCODE_ZDOTDIR".into(), own));
                }
                shell.env.push(("ZDOTDIR".into(), dir.to_string_lossy().into_owned()));
            }
        }
        _ => {}
    }
    shell
}

/// cmd's prompt with the directory announced in front of it (OSC 9;9, `$P`
/// being the directory), as Windows Terminal suggests: the user's own prompt
/// after it, or cmd's usual one. Marked at both ends; cmd has no way to say
/// when a command starts or how it went.
fn cmd_prompt(own: Option<String>) -> String {
    format!("$E]9;9;$P$E\\$E]133;A$E\\{}$E]133;B$E\\", own.as_deref().unwrap_or("$P$G"))
}

/// Run by bash before each prompt: says how the last command went and that
/// the prompt begins, runs the user's own command with `$?` as it was, and
/// marks the end of the prompt, which that command may have made anew.
/// With `directory` it also announces the directory: Git Bash's
/// `$PWD` is its own kind of path (`/tmp` is the Windows temp folder);
/// `pwd -W`, built into it, gives the Windows one without starting a process.
/// The line break it ends with is dropped where the report is read.
fn bash_prompt_command(own: Option<String>, directory: bool) -> String {
    let mut line = String::from(r#"__wercode_code=$?; printf '\e]133;D;%s\a' "$__wercode_code"; "#);
    if directory {
        line += r#"printf '\e]9;9;'; pwd -W 2>/dev/null; printf '\a'; "#;
    }
    line += r"printf '\e]133;A\a'; ";
    if let Some(own) = own {
        let own = own.trim_end_matches(|c: char| c == ';' || c.is_whitespace());
        line += &format!("__wercode_was() {{ return $1; }}; __wercode_was $__wercode_code; {own}; ");
    }
    line += r#"[[ "$PS1" == *'133;B'* ]] || PS1="$PS1\[\e]133;B\a\]""#;
    line
}

#[cfg(windows)]
fn auto() -> Shell {
    for name in ["pwsh.exe", "powershell.exe"] {
        if let Some(program) = find_in_path(name) {
            return Shell { program, args: vec!["-NoLogo".into()], ..Shell::default() };
        }
    }
    let cmd = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("cmd.exe"));
    Shell { program: cmd, ..Shell::default() }
}

#[cfg(not(windows))]
fn auto() -> Shell {
    let program = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
    Shell { program, args: vec!["-l".into()], ..Shell::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_finds_something() {
        let s = resolve("auto", &[]);
        assert!(!s.program.as_os_str().is_empty());
    }

    #[test]
    fn every_offered_shell_exists_and_is_listed_once() {
        let found = available();
        assert!(!found.is_empty());
        for (index, shell) in found.iter().enumerate() {
            assert!(Path::new(&shell.setting).is_file(), "{shell:?}");
            assert!(found[..index].iter().all(|f| f.setting != shell.setting));
        }
    }

    #[test]
    fn the_editor_line_suits_the_shell() {
        assert_eq!(editor_line(" vim ", "notes.txt", true), "vim notes.txt");
        assert_eq!(editor_line("code --wait", "\"my notes.txt\"", false), "code --wait \"my notes.txt\"");
        let quoted = r#""C:\Program Files\Vim\vim.exe""#;
        assert_eq!(editor_line(quoted, "a.txt", true), format!("& {quoted} a.txt"));
        assert_eq!(editor_line(quoted, "a.txt", false), format!("{quoted} a.txt"));
        assert_eq!(editor_line("'nvim'", "a.txt", true), "& 'nvim' a.txt");

        // A program's whole path with spaces, as Windows users often set it.
        let dir = std::env::temp_dir().join(format!("wercode editor {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("ed.exe");
        std::fs::write(&program, "").unwrap();
        let shown = program.to_string_lossy();
        assert_eq!(editor_line(&shown, "a.txt", true), format!("& \"{shown}\" a.txt"));
        assert_eq!(editor_line(&shown, "a.txt", false), format!("\"{shown}\" a.txt"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cmd_and_bash_announce_their_directory_before_the_users_prompt() {
        assert_eq!(cmd_prompt(None), r"$E]9;9;$P$E\$E]133;A$E\$P$G$E]133;B$E\");
        assert_eq!(cmd_prompt(Some("$T $P$G".into())), r"$E]9;9;$P$E\$E]133;A$E\$T $P$G$E]133;B$E\");
        assert!(bash_prompt_command(None, true).contains("pwd -W"));
        assert!(!bash_prompt_command(None, false).contains("pwd -W"));
        assert!(bash_prompt_command(Some("history -a; ".into()), true).contains("; history -a; [["));
        let shell = |program: &str| with_integration(Shell { program: PathBuf::from(program), ..Shell::default() });
        let names = |shell: Shell| shell.env.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        if cfg!(windows) {
            assert_eq!(names(shell(r"C:\Windows\System32\cmd.exe")), ["PROMPT"]);
            assert_eq!(names(shell(r"C:\Program Files\Git\bin\bash.exe")), ["PROMPT_COMMAND", "PS0"]);
        }
        assert_eq!(names(shell("bash")), ["PROMPT_COMMAND", "PS0"]);
        assert!(names(shell("pwsh")).is_empty());
    }

    #[test]
    fn powershell_is_told_by_its_program() {
        let shell = |program: &str| Shell { program: PathBuf::from(program), ..Shell::default() };
        assert!(shell("PowerShell.EXE").is_powershell());
        assert!(shell("/usr/bin/pwsh").is_powershell());
        assert!(!shell("/bin/zsh").is_powershell());
        // A backslash parts a path only on Windows.
        if cfg!(windows) {
            assert!(shell(r"C:\Program Files\PowerShell\7\pwsh.exe").is_powershell());
            assert!(!shell(r"C:\Windows\System32\cmd.exe").is_powershell());
        }
    }
}
