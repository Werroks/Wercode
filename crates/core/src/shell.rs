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
/// every time it shows one. Runs after the profile, so a custom prompt is kept.
/// No double quotes inside: the text travels as one command-line argument.
const POWERSHELL_INTEGRATION: &str = "$Global:__wercode_prompt = $function:prompt; \
function Global:prompt { \
$l = $ExecutionContext.SessionState.Path.CurrentLocation; \
if ($l.Provider.Name -eq 'FileSystem') { \
[Console]::Write('' + [char]27 + ']9;9;' + $l.ProviderPath + [char]7) }; \
& $Global:__wercode_prompt }";

/// Adds what the shell needs to report its working directory, when we know
/// how to ask and the user has not given the shell a command of their own.
/// On macOS and Linux the system says where any shell is, so only Windows
/// shells are asked: PowerShell through its prompt function, cmd through
/// `PROMPT` and Git Bash through `PROMPT_COMMAND`.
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
    if cfg!(windows) {
        let own = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        match shell.stem().as_str() {
            "cmd" => shell.env.push(("PROMPT".into(), cmd_prompt(own("PROMPT")))),
            "bash" | "sh" => shell.env.push(("PROMPT_COMMAND".into(), bash_prompt_command(own("PROMPT_COMMAND")))),
            _ => {}
        }
    }
    shell
}

/// cmd's prompt with the directory announced in front of it (OSC 9;9, `$P`
/// being the directory), as Windows Terminal suggests: the user's own prompt
/// after it, or cmd's usual one.
fn cmd_prompt(own: Option<String>) -> String {
    format!("$E]9;9;$P$E\\{}", own.as_deref().unwrap_or("$P$G"))
}

/// Run by bash before each prompt: announces the directory. Git Bash's
/// `$PWD` is its own kind of path (`/tmp` is the Windows temp folder);
/// `pwd -W`, built into it, gives the Windows one without starting a process.
/// The line break it ends with is dropped where the report is read.
fn bash_prompt_command(own: Option<String>) -> String {
    const ANNOUNCE: &str = r#"printf '\e]9;9;'; pwd -W 2>/dev/null; printf '\a'"#;
    match own {
        Some(own) => format!("{ANNOUNCE}; {own}"),
        None => ANNOUNCE.into(),
    }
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
        assert_eq!(cmd_prompt(None), r"$E]9;9;$P$E\$P$G");
        assert_eq!(cmd_prompt(Some("$T $P$G".into())), r"$E]9;9;$P$E\$T $P$G");
        let announce = r#"printf '\e]9;9;'; pwd -W 2>/dev/null; printf '\a'"#;
        assert_eq!(bash_prompt_command(None), announce);
        assert_eq!(bash_prompt_command(Some("history -a".into())), format!("{announce}; history -a"));
        let shell = |program: &str| with_integration(Shell { program: PathBuf::from(program), ..Shell::default() });
        let names = |shell: Shell| shell.env.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        if cfg!(windows) {
            assert_eq!(names(shell(r"C:\Windows\System32\cmd.exe")), ["PROMPT"]);
            assert_eq!(names(shell(r"C:\Program Files\Git\bin\bash.exe")), ["PROMPT_COMMAND"]);
        } else {
            assert!(names(shell("/bin/bash")).is_empty(), "the system says where it is");
        }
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
