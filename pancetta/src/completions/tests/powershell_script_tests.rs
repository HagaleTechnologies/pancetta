// PAN-620.
use super::*;
use clap::CommandFactory;

/// The generated node whose `path` is `path`, up to the next node.
fn node<'a>(s: &'a str, path: &str) -> &'a str {
    s.split(&format!("            path = {}\n", ps_quote(path)))
        .nth(1)
        .unwrap_or_else(|| panic!("no node {path:?}"))
        .split("\n        }\n")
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
                .help("Config file. Read once"),
        )
        .arg(Arg::new("dir").long("dir").value_hint(ValueHint::DirPath))
        .arg(
            Arg::new("quiet")
                .short('q')
                .long("quiet")
                .action(ArgAction::SetTrue)
                .help("Say nothing, it's quiet"),
        )
        .arg(Arg::new("verbose").short('v').action(ArgAction::Count))
        .arg(Arg::new("tag").long("tag").action(ArgAction::Append))
        .arg(Arg::new("seconds").long("seconds").num_args(0..=1))
        .arg(
            Arg::new("format")
                .long("format")
                .value_parser(["text", "json"]),
        )
        .arg(Arg::new("secret").long("secret").hide(true))
        .subcommand(
            Command::new("go")
                .about("Go somewhere \u{2014} fast. Then stop")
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
    let s = script(Shell::Powershell, cmd.clone());
    let root = node(&s, "");
    for child in cmd.get_subcommands().filter(|c| !c.is_hide_set()) {
        let name = child.get_name();
        let d = ps_description(child.get_about());
        assert!(
            root.contains(&format!("@{{ n = '{name}'; p = '{name}'; d = {d} }}")),
            "missing {name}"
        );
        let block = node(&s, name);
        for arg in child.get_arguments().filter(|a| !a.is_hide_set()) {
            if let Some(long) = arg.get_long() {
                assert!(
                    block.contains(&format!("@{{ n = '--{long}'; d = ")),
                    "missing {long} from {name}"
                );
            }
        }
    }
    assert!(root.contains("@{ n = '--headless'; d = 'Disable TUI (run in headless mode)' }"));
    assert!(root.contains("n = 'completions'"));
    assert!(root.contains("n = 'help'"));
    assert!(node(&s, "completions").contains("vals = @('zsh', 'bash', 'powershell')"));
}

#[test]
fn argument_kinds_map_to_powershell_data() {
    let s = script(Shell::Powershell, toy());
    let root = node(&s, "");
    let go = node(&s, "go");
    for fragment in [
        "@{ n = '-c'; d = 'Config file' }",
        "@{ n = '--config'; d = 'Config file' }",
        "@{ n = '-v'; d = '' }",
        "@{ n = @('-c', '--config'); o = $false; v = @() }",
        "@{ n = @('--dir'); o = $false; v = @() }",
        "@{ n = @('--tag'); o = $false; v = @() }",
        "@{ n = @('--seconds'); o = $true; v = @() }",
        "@{ n = @('--format'); o = $false; v = @('text', 'json') }",
        "vals = @()",
        "@{ n = 'go'; p = 'go'; d = ('' + 'Go somewhere ' + [char]0x2014 + ' fast') }",
    ] {
        assert!(root.contains(fragment), "missing {fragment}\n{root}");
    }
    assert_eq!(root.matches("n = '--seconds'").count(), 1);
    assert_eq!(root.matches("n = '--tag'").count(), 1);
    assert!(go.contains("vals = @('here', 'there')"));
    assert!(go.contains("cmds = @(\n            )"));
    assert!(!s.contains("'target'"));
    assert!(!s.contains("'rest'"));
    assert!(!s.contains("secret"));
    assert!(!s.contains("hidden"));
    assert_eq!(s.matches('{').count(), s.matches('}').count());
    assert_eq!(s.matches('(').count(), s.matches(')').count());
    assert!(!s.contains('\x1b'));
    assert!(s.is_ascii());
}

#[test]
fn descriptions_and_escaping_follow_powershell_rules() {
    assert_eq!(ps_quote("zsh"), "'zsh'");
    assert_eq!(ps_quote(""), "''");
    assert_eq!(ps_quote("it's $x `y`"), "'it''s $x `y`'");
    assert_eq!(ps_quote("a\u{2019}b"), "('' + 'a' + [char]0x2019 + 'b')");
    assert_eq!(ps_quote("\u{1F4FB}"), "('' + [char]0xD83D + [char]0xDCFB)");
    let s = script(Shell::Powershell, toy());
    assert!(s.contains("d = 'Say nothing, it''s quiet'"));
    assert!(!s.contains("Read once"));
    assert!(!s.contains("Then stop"));
    let live = script(Shell::Powershell, crate::Cli::command());
    assert!(live.is_ascii());
    assert!(!live.contains('\x1b'));
    assert!(live.contains("Print help (see more with ''--help'')"));
    assert!(live.contains(&ps_quote(
        "Show this station's agent identity and fingerprint words, for TOFU comparison against a client (e.g. panino) \u{2014} read-only, no network calls"
    )));
}

#[test]
fn completer_is_a_native_argument_completer() {
    let s = script(Shell::Powershell, crate::Cli::command());
    assert!(s.starts_with("# PowerShell completion for pancetta\n"));
    assert!(s.contains("Register-ArgumentCompleter -Native -CommandName pancetta -ScriptBlock {"));
    assert!(s.contains("param($wordToComplete, $commandAst, $cursorPosition)"));
    for kind in ["'ParameterName'", "'Command'", "'ParameterValue'"] {
        assert!(
            s.lines().any(
                |l| l.contains("[System.Management.Automation.CompletionResult]::new(")
                    && l.contains(kind)
            ),
            "missing {kind}"
        );
    }
    assert!(s.ends_with("}\n"));
}

#[test]
fn prior_quoted_subcommands_use_the_parsed_literal_value() {
    let s = script(Shell::Powershell, toy());
    assert!(s.contains(
        "if ($_ -is [System.Management.Automation.Language.StringConstantExpressionAst]) { $_.Value }"
    ));
    assert!(s.contains("else { $_.Extent.Text }"));
}

#[test]
fn options_after_a_positional_still_offer_their_values() {
    // `pancetta benchmark-decode recording.wav --format j`: the WAV path names no
    // child, so the walker keeps the node and goes on reading options after it.
    let s = script(Shell::Powershell, crate::Cli::command());
    assert!(node(&s, "benchmark-decode")
        .contains("@{ n = @('--format'); o = $false; v = @('text', 'json') }"));
    assert!(!s.contains("{ break }"), "the walker stops at a positional");
    let flag = s.find("if ($word.StartsWith('-')) {").unwrap();
    let fixed = s.find("if ($positional) { continue }").unwrap();
    let marks = s
        .find("if ($child.Count -eq 0) { $positional = $true; continue }")
        .unwrap();
    assert!(flag < fixed && fixed < marks);
}
