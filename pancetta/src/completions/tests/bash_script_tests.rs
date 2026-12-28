// PAN-620.
use super::*;
use clap::CommandFactory;

/// The body of the generated bash function `name`, up to its closing brace.
fn function_body<'a>(s: &'a str, name: &str) -> &'a str {
    s.split(&format!("\n{name}() {{\n"))
        .nth(1)
        .unwrap_or_else(|| panic!("no function {name}"))
        .split("\n}\n")
        .next()
        .unwrap()
}

fn toy() -> Command {
    use clap::{Arg, ArgAction, ValueHint};
    Command::new("toy")
        .arg(
            Arg::new("config")
                .short('c')
                .long("config")
                .value_parser(clap::value_parser!(std::path::PathBuf))
                .help("Config file"),
        )
        .arg(Arg::new("dir").long("dir").value_hint(ValueHint::DirPath))
        .arg(
            Arg::new("quiet")
                .short('q')
                .long("quiet")
                .visible_alias("silent")
                .action(ArgAction::SetTrue),
        )
        .arg(Arg::new("verbose").short('v').action(ArgAction::Count))
        .arg(Arg::new("tag").long("tag").action(ArgAction::Append))
        .arg(Arg::new("seconds").long("seconds").num_args(0..=1))
        .arg(
            Arg::new("format")
                .long("format")
                .value_parser(["text", "json"]),
        )
        .arg(Arg::new("quote").long("quote").value_parser(["a'b"]))
        .arg(Arg::new("secret").long("secret").hide(true))
        .subcommand(
            Command::new("go")
                .about("Go somewhere. Then stop")
                .visible_alias("move")
                .arg(Arg::new("target").required(true))
                .arg(Arg::new("where").value_parser(["here", "there"]))
                .arg(Arg::new("rest").num_args(1..)),
        )
        .subcommand(Command::new("hidden").hide(true))
}

#[test]
fn every_subcommand_and_long_flag_is_offered() {
    let mut cmd = crate::Cli::command();
    cmd.build();
    let s = script(Shell::Bash, cmd.clone());
    let root = function_body(&s, "_pancetta_root");
    for child in cmd.get_subcommands().filter(|c| !c.is_hide_set()) {
        let name = child.get_name();
        assert!(root.contains(&format!("'{name}'")), "missing {name}");
        let body = function_body(&s, &format!("_pancetta__{}", name.replace('-', "_")));
        for arg in child.get_arguments().filter(|a| !a.is_hide_set()) {
            if let Some(long) = arg.get_long() {
                assert!(
                    body.contains(&format!("'--{long}'")),
                    "missing {long} from {name}"
                );
            }
        }
    }
    assert!(root.contains("'completions'"));
    assert!(root.contains("'help'"));
    assert!(root.contains("'--headless'"));
    assert!(function_body(&s, "_pancetta__doctor").contains("'--json'"));
    assert!(function_body(&s, "_pancetta__completions")
        .contains("_pancetta_words 'zsh' 'bash' 'powershell'"));
}

#[test]
fn argument_kinds_map_to_bash_words() {
    let s = script(Shell::Bash, toy());
    let root = function_body(&s, "_toy_root");
    let go = function_body(&s, "_toy__go");
    for fragment in [
        // Value-taking options skip their value while walking the line.
        "'-c'|'--config')\n                (( i += 2 ))",
        "'--dir')\n                (( i += 2 ))",
        "'--tag')\n                (( i += 2 ))",
        "'--seconds')\n                (( i += 1 ))",
        // Values: files, directories and possible values.
        "'-c'|'--config') compopt -o filenames 2>/dev/null; local candidate;",
        "'--dir') compopt -o filenames 2>/dev/null; local candidate;",
        "done < <(compgen -A file -- \"$cur\"); return;;",
        "done < <(compgen -A directory -- \"$cur\"); return;;",
        "'--format') _toy_words 'text' 'json'; return;;",
        "'--quote') _toy_words 'a'\\''b'; return;;",
        "'--tag') return;;",
        // Subcommand dispatch, including the visible alias.
        "'go'|'move') _toy__go $(( i + 1 )); return;;",
        "_toy_words '--config' '--dir' '--quiet' '--silent' '--tag' '--seconds' '--format' '--quote' '--help'",
        "_toy_words '-c' '-q' '-v' '-h'",
        "_toy_words 'go' 'move' 'help'",
    ] {
        assert!(root.contains(fragment), "missing {fragment}\n{root}");
    }
    // The optional value has no candidates, so its value falls through to normal completion.
    assert!(!root.contains("'--seconds') return;;"));
    assert_eq!(root.matches("'--tag'").count(), 3);
    assert!(go.contains("_toy_words 'here' 'there'"));
    // Positionals without values emit no word list of their own.
    assert!(!s.contains("'target'"));
    assert!(!s.contains("'rest'"));
    assert!(!s.contains("secret"));
    assert!(!s.contains("hidden"));
    assert!(!s.contains('\x1b'));
}

#[test]
fn values_and_words_follow_bash_quoting() {
    assert_eq!(bash_word("zsh"), "'zsh'");
    assert_eq!(bash_word("a'b"), "'a'\\''b'");
    assert_eq!(bash_word("$x `y` *"), "'$x `y` *'");
    let s = script(Shell::Bash, toy());
    // Word lists hold names and values only; descriptions are zsh and PowerShell's.
    assert!(!s.contains("Config file"));
    assert!(!s.contains("Go somewhere"));
    assert!(!s.contains("compgen -W"));
    assert!(!script(Shell::Bash, crate::Cli::command()).contains('\x1b'));
}

#[test]
fn script_is_framed_and_registered() {
    let s = script(Shell::Bash, crate::Cli::command());
    assert!(s.starts_with("# bash completion for pancetta\n"));
    assert!(s.ends_with("\ncomplete -o default -F _pancetta pancetta\n"));
    let root = function_body(&s, "_pancetta_root");
    assert!(root.contains("'--help'"));
    assert!(root.contains("'--version'"));
    assert!(s.contains("\n_pancetta() {\n"));
    assert!(s.contains("    _pancetta_root 1\n"));
}
