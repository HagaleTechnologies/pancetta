//! PAN-377 and PAN-620: generate zsh, bash and PowerShell completions from clap without clap_complete.
use clap::{Arg, ArgAction, Command, ValueHint};
use std::io::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Shell {
    Zsh,
    Bash,
    // Pinned: a `PowerShell` spelling would kebab-case to `power-shell`, and
    // clippy's enum_variant_names refuses `PowerShell` inside `Shell`.
    #[value(name = "powershell")]
    Powershell,
}

pub(crate) fn script(shell: Shell, cmd: Command) -> String {
    match shell {
        Shell::Zsh => zsh(cmd),
        Shell::Bash => bash(cmd),
        Shell::Powershell => powershell(cmd),
    }
}

pub(crate) fn write_script(out: &mut impl Write, script: &str) -> io::Result<()> {
    match out.write_all(script.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

fn first_sentence(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let bytes = collapsed.as_bytes();
    // A `.` that closes a dotted abbreviation (`.`, one letter, `.`, as in `e.g.`) ends no sentence.
    let abbreviation =
        |i: usize| i >= 2 && bytes[i - 2] == b'.' && bytes[i - 1].is_ascii_alphabetic();
    let cut = (0..bytes.len().saturating_sub(2))
        .find(|&i| {
            bytes[i] == b'.'
                && bytes[i + 1] == b' '
                && bytes[i + 2].is_ascii_uppercase()
                && !abbreviation(i)
        })
        .unwrap_or(bytes.len());
    collapsed[..cut].trim_end_matches('.').to_owned()
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\'', "'\\''")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace(':', "\\:")
        .replace('$', "\\$")
        .replace('`', "\\`")
}

fn description(text: Option<&clap::builder::StyledStr>) -> String {
    text.map(|s| format!("[{}]", escape(&first_sentence(&s.to_string()))))
        .unwrap_or_default()
}

fn value_action(arg: &Arg) -> String {
    let values: Vec<_> = arg
        .get_possible_values()
        .into_iter()
        .filter(|v| !v.is_hide_set())
        .map(|v| {
            escape(v.get_name())
                .replace(' ', "\\ ")
                .replace('(', "\\(")
                .replace(')', "\\)")
        })
        .collect();
    if !values.is_empty() {
        return format!("({})", values.join(" "));
    }
    match arg.get_value_hint() {
        ValueHint::AnyPath | ValueHint::FilePath => "_files",
        ValueHint::DirPath => "_files -/",
        ValueHint::ExecutablePath => "_absolute_command_paths",
        ValueHint::CommandName => "_command_names -e",
        ValueHint::Hostname => "_hosts",
        ValueHint::Url => "_urls",
        ValueHint::Username => "_users",
        ValueHint::EmailAddress => "_email_addresses",
        _ => "",
    }
    .to_owned()
}

fn arg_specs(arg: &Arg) -> Vec<String> {
    if arg.is_hide_set() {
        return vec![];
    }
    let desc = description(arg.get_help());
    let name = arg
        .get_value_names()
        .and_then(|n| n.first())
        .map(|n| n.to_string())
        .unwrap_or_else(|| arg.get_id().as_str().to_ascii_uppercase());
    let action = value_action(arg);
    if arg.is_positional() {
        let repeat = arg.get_num_args().is_some_and(|n| n.max_values() > 1)
            || matches!(arg.get_action(), ArgAction::Append);
        let prefix = if repeat {
            "*::"
        } else if arg.is_required_set() {
            ":"
        } else {
            "::"
        };
        let help = arg
            .get_help()
            .map(|s| format!(" -- {}", escape(&first_sentence(&s.to_string()))))
            .unwrap_or_default();
        return vec![format!("'{prefix}{name}{help}:{action}'")];
    }
    let mut names = Vec::new();
    if let Some(short) = arg.get_short() {
        names.push(format!("-{short}"));
    }
    if let Some(long) = arg.get_long() {
        names.push(format!("--{long}"));
    }
    names.extend(
        arg.get_visible_short_aliases()
            .unwrap_or_default()
            .iter()
            .map(|v| format!("-{v}")),
    );
    names.extend(
        arg.get_visible_aliases()
            .unwrap_or_default()
            .iter()
            .map(|v| format!("--{v}")),
    );
    names
        .into_iter()
        .map(|flag| {
            let repeat = if matches!(arg.get_action(), ArgAction::Count | ArgAction::Append) {
                "*"
            } else {
                ""
            };
            if arg.get_action().takes_values() {
                let separator = if flag.starts_with('-') && !flag.starts_with("--") {
                    "+"
                } else {
                    "="
                };
                let colon = if arg.get_num_args().is_some_and(|n| n.min_values() == 0) {
                    "::"
                } else {
                    ":"
                };
                format!("'{repeat}{flag}{separator}{desc}{colon}{name}:{action}'")
            } else {
                format!("'{repeat}{flag}{desc}'")
            }
        })
        .collect()
}

fn function_name(path: &[String]) -> String {
    format!(
        "_{}",
        path.iter()
            .map(|p| p.replace('-', "_"))
            .collect::<Vec<_>>()
            .join("__")
    )
}

fn command_block(cmd: &Command, path: &[String], out: &mut String) {
    out.push_str("_arguments \"${_arguments_options[@]}\" : \\\n");
    let mut args: Vec<_> = cmd.get_arguments().filter(|a| !a.is_positional()).collect();
    let mut positional: Vec<_> = cmd.get_arguments().filter(|a| a.is_positional()).collect();
    positional.sort_by_key(|a| a.get_index());
    args.extend(positional);
    for arg in args {
        for spec in arg_specs(arg) {
            out.push_str(&format!("{spec} \\\n"));
        }
    }
    let children: Vec<_> = cmd.get_subcommands().filter(|c| !c.is_hide_set()).collect();
    if !children.is_empty() {
        out.push_str(&format!(
            "\":: :{}_commands\" \\\n\"*::: :->{}\" \\\n",
            function_name(path),
            path.last().unwrap()
        ));
    }
    out.push_str("&& ret=0\n");
    if children.is_empty() {
        return;
    }
    out.push_str(&format!("    case $state in\n    ({})\n        words=($line[1] \"${{words[@]}}\")\n        (( CURRENT += 1 ))\n        curcontext=\"${{curcontext%:*:*}}:{}-command-$line[1]:\"\n        case $line[1] in\n", path.last().unwrap(), path.join("-")));
    for child in children {
        let mut child_path = path.to_vec();
        child_path.push(child.get_name().to_owned());
        out.push_str(&format!("            ({})\n", child.get_name()));
        command_block(child, &child_path, out);
        out.push_str(";;\n");
    }
    out.push_str("        esac\n    ;;\nesac\n");
}

fn describe_functions(cmd: &Command, path: &[String], out: &mut String) {
    let children: Vec<_> = cmd.get_subcommands().filter(|c| !c.is_hide_set()).collect();
    if !children.is_empty() {
        let name = format!("{}_commands", function_name(path));
        out.push_str(&format!(
            "(( $+functions[{name}] )) ||\n{name}() {{\n    local commands; commands=(\n"
        ));
        for child in &children {
            let desc = child
                .get_about()
                .map(|a| escape(&first_sentence(&a.to_string())))
                .unwrap_or_default();
            out.push_str(&format!("'{}:{}' \\\n", child.get_name(), desc));
        }
        out.push_str(&format!(
            "    )\n    _describe -t commands '{} commands' commands \"$@\"\n}}\n",
            path.join(" ")
        ));
    }
    for child in children {
        let mut p = path.to_vec();
        p.push(child.get_name().to_owned());
        describe_functions(child, &p, out);
    }
}

fn zsh(mut cmd: Command) -> String {
    cmd.build();
    let bin = cmd.get_bin_name().unwrap_or(cmd.get_name()).to_owned();
    let mut out = format!("#compdef {bin}\n\nautoload -U is-at-least\n\n_{}() {{\n    typeset -A opt_args\n    typeset -a _arguments_options\n    local ret=1\n\n    if is-at-least 5.2; then\n        _arguments_options=(-s -S -C)\n    else\n        _arguments_options=(-s -C)\n    fi\n\n    local context curcontext=\"$curcontext\" state line\n", bin.replace('-', "_"));
    command_block(&cmd, std::slice::from_ref(&bin), &mut out);
    out.push_str("}\n\n");
    describe_functions(&cmd, std::slice::from_ref(&bin), &mut out);
    out.push_str(&format!("\nif [ \"$funcstack[1]\" = \"_{}\" ]; then\n    _{} \"$@\"\nelse\n    compdef _{} {}\nfi\n", bin, bin, bin, bin));
    out
}

fn visible_children(cmd: &Command) -> Vec<&Command> {
    cmd.get_subcommands().filter(|c| !c.is_hide_set()).collect()
}

fn visible_flags(cmd: &Command) -> Vec<&Arg> {
    cmd.get_arguments()
        .filter(|a| !a.is_positional() && !a.is_hide_set())
        .collect()
}

fn possible_values(arg: &Arg) -> Vec<String> {
    arg.get_possible_values()
        .into_iter()
        .filter(|v| !v.is_hide_set())
        .map(|v| v.get_name().to_owned())
        .collect()
}

fn flag_names(arg: &Arg) -> Vec<String> {
    let mut names = Vec::new();
    names.extend(arg.get_short().map(|s| format!("-{s}")));
    names.extend(arg.get_long().map(|l| format!("--{l}")));
    names.extend(
        arg.get_visible_short_aliases()
            .unwrap_or_default()
            .iter()
            .map(|v| format!("-{v}")),
    );
    names.extend(
        arg.get_visible_aliases()
            .unwrap_or_default()
            .iter()
            .map(|v| format!("--{v}")),
    );
    names
}

fn command_names(cmd: &Command) -> Vec<String> {
    std::iter::once(cmd.get_name())
        .chain(cmd.get_visible_aliases())
        .map(str::to_owned)
        .collect()
}

fn optional_value(arg: &Arg) -> bool {
    arg.get_num_args().is_some_and(|n| n.min_values() == 0)
}

/// Values a command without visible subcommands offers in place of children:
/// those of its first visible positional (by index) that has possible values.
fn leaf_values(cmd: &Command) -> Vec<String> {
    if !visible_children(cmd).is_empty() {
        return vec![];
    }
    let mut positional: Vec<_> = cmd
        .get_arguments()
        .filter(|a| a.is_positional() && !a.is_hide_set())
        .collect();
    positional.sort_by_key(|a| a.get_index());
    positional
        .into_iter()
        .map(possible_values)
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

/// One single-quoted bash word: everything inside is literal except `'`.
fn bash_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn bash_words(words: &[String]) -> String {
    words
        .iter()
        .map(|w| bash_word(w))
        .collect::<Vec<_>>()
        .join(" ")
}

fn bash_function(base: &str, path: &[String]) -> String {
    if path.is_empty() {
        return format!("_{base}_root");
    }
    let segments: Vec<_> = path.iter().map(|p| p.replace('-', "_")).collect();
    format!("_{base}__{}", segments.join("__"))
}

/// How bash completes the value of `arg`; `None` when it offers no candidates.
fn bash_value_action(arg: &Arg, base: &str) -> Option<String> {
    let values = possible_values(arg);
    if !values.is_empty() {
        return Some(format!("_{base}_words {}", bash_words(&values)));
    }
    let (kind, filenames) = match arg.get_value_hint() {
        ValueHint::AnyPath | ValueHint::FilePath => ("file", true),
        ValueHint::DirPath => ("directory", true),
        ValueHint::CommandName | ValueHint::ExecutablePath => ("command", false),
        _ => return None,
    };
    let quote = if filenames {
        "compopt -o filenames 2>/dev/null; "
    } else {
        ""
    };
    Some(format!(
        "{quote}local candidate; while IFS= read -r candidate; do COMPREPLY+=( \"$candidate\" ); done < <(compgen -A {kind} -- \"$cur\")"
    ))
}

fn bash_node(cmd: &Command, base: &str, path: &[String], out: &mut String) {
    let flags = visible_flags(cmd);
    let children = visible_children(cmd);
    out.push_str(&format!(
        "{}() {{\n    local i=\"$1\"\n    while (( i < cword )); do\n        case \"${{words[i]}}\" in\n",
        bash_function(base, path)
    ));
    for arg in flags.iter().filter(|a| a.get_action().takes_values()) {
        let patterns = flag_names(arg)
            .iter()
            .map(|n| bash_word(n))
            .collect::<Vec<_>>()
            .join("|");
        if optional_value(arg) {
            // An optional value is the next word unless that word is a flag, as clap reads it.
            out.push_str(&format!("            {patterns})\n                (( i += 1 ))\n                if (( i < cword )) && [[ \"${{words[i]}}\" != -* ]]; then\n                    (( i += 1 ))\n                fi\n                continue;;\n"));
        } else {
            out.push_str(&format!("            {patterns})\n                (( i += 2 ))\n                continue;;\n"));
        }
    }
    for child in &children {
        let mut child_path = path.to_vec();
        child_path.push(child.get_name().to_owned());
        let patterns = command_names(child)
            .iter()
            .map(|n| bash_word(n))
            .collect::<Vec<_>>()
            .join("|");
        out.push_str(&format!(
            "            {patterns}) {} $(( i + 1 )); return;;\n",
            bash_function(base, &child_path)
        ));
    }
    out.push_str("            -*) (( i += 1 )); continue;;\n            *) break;;\n        esac\n    done\n    case \"$prev\" in\n");
    for arg in flags.iter().filter(|a| a.get_action().takes_values()) {
        let action = match bash_value_action(arg, base) {
            Some(action) => format!("{action}; return;;"),
            // A required value with no known candidates offers none (filenames via `-o default`).
            None if !optional_value(arg) => "return;;".to_owned(),
            None => continue,
        };
        let patterns = flag_names(arg)
            .iter()
            .map(|n| bash_word(n))
            .collect::<Vec<_>>()
            .join("|");
        out.push_str(&format!("        {patterns}) {action}\n"));
    }
    out.push_str("    esac\n    [[ -n \"$pre\" ]] && return\n");
    let names: Vec<String> = flags.iter().flat_map(|a| flag_names(a)).collect();
    let longs: Vec<String> = names
        .iter()
        .filter(|n| n.starts_with("--"))
        .cloned()
        .collect();
    let shorts: Vec<String> = names
        .iter()
        .filter(|n| !n.starts_with("--"))
        .cloned()
        .collect();
    out.push_str(&format!(
        "    if [[ \"$cur\" == --* ]]; then\n        _{base}_words {}\n        return\n    fi\n    if [[ \"$cur\" == -* ]]; then\n        _{base}_words {}\n        return\n    fi\n",
        bash_words(&longs),
        bash_words(&shorts)
    ));
    let words: Vec<String> = if children.is_empty() {
        leaf_values(cmd)
    } else {
        children.iter().flat_map(|c| command_names(c)).collect()
    };
    out.push_str(&format!("    _{base}_words {}\n}}\n", bash_words(&words)));
    for child in children {
        let mut child_path = path.to_vec();
        child_path.push(child.get_name().to_owned());
        bash_node(child, base, &child_path, out);
    }
}

const BASH_PRELUDE: &str = r#"# bash completion for BIN
# Generated by `BIN completions bash` from the live command tree; do not edit.

_BASE_words() {
    local w
    for w in "$@"; do
        [[ "$w" == "$cur"* ]] && COMPREPLY+=( "$w" )
    done
    return 0
}

_BASE() {
    local -a words=() pieces=()
    local line="$COMP_LINE" rest part prefix="" cur prev="" pre="" operator="" chunk="" char=""
    local i j last cword=-1 is_break after_break=0 target=0 gap=0 previous_piece="" previous_argument=0 angle=0 next_angle=0
    COMPREPLY=()
    # A break run can contain both a redirect and argument fragments (for
    # example '>>='). Separate those boundaries without splitting quoted words.
    for (( i = 0; i <= COMP_CWORD; i++ )); do
        part="${COMP_WORDS[i]-}"
        if [[ -n "$part" && "$part" != *[!:=@\<\>]* ]]; then
            chunk=""
            for (( j = 0; j < ${#part}; j++ )); do
                char="${part:j:1}"
                next_angle=0
                [[ "$char" == '<' || "$char" == '>' ]] && next_angle=1
                if [[ -n "$chunk" ]] && (( angle != next_angle )); then
                    pieces+=( "$chunk" )
                    chunk=""
                fi
                chunk+="$char"
                angle=$next_angle
            done
            pieces+=( "$chunk" )
        else
            pieces+=( "$part" )
        fi
    done
    last=$(( ${#pieces[@]} - 1 ))
    # Readline splits unquoted operators and argument breaks into raw pieces.
    # Remove completed shell redirects before walking the command tree.
    for (( i = 0; i <= last; i++ )); do
        part="${pieces[i]}"
        rest="${line#"${line%%[![:space:]]*}"}"
        gap=0
        [[ "$line" != "$rest" ]] && gap=1
        operator=""
        case "$part" in
            '<'|'>'|'>>'|'<>'|'>|') operator="$part";;
        esac
        if [[ -n "$operator" ]]; then
            # A touching, unquoted decimal word is the redirect's fd.
            if (( ! gap && previous_argument && cword > 0 )) && [[ -n "$previous_piece" && "$previous_piece" != *[!0-9]* ]]; then
                unset 'words[cword]'
                (( cword -= 1 ))
            fi
            (( i == last )) && return 0
            target=1
            after_break=0
            line="${rest#"$part"}"
            previous_piece="$part"
            previous_argument=0
            continue
        fi
        if (( target == 2 && gap )); then target=0; fi
        if (( target )); then
            (( i == last )) && return 0
            target=2
            after_break=0
            line="${rest#"$part"}"
            previous_piece="$part"
            previous_argument=0
            continue
        fi
        is_break=0
        [[ -n "$part" && "$part" != *[!:=@]* ]] && is_break=1
        if (( cword >= 0 && (is_break || after_break) )) && (( ! gap )); then
            (( i == last )) && prefix="${words[cword]}"
            words[cword]+="$part"
        else
            (( cword += 1 ))
            words[cword]="$part"
        fi
        after_break=$is_break
        line="${rest#"$part"}"
        previous_piece="$part"
        previous_argument=1
    done
    # Match prior arguments enclosed in a single pair of quotes.
    for (( i = 1; i < cword; i++ )); do
        part="${words[i]}"
        case "$part" in
            \'*\'|\"*\") words[i]="${part:1:${#part}-2}";;
        esac
    done
    cur="${words[cword]}"
    (( cword > 0 )) && prev="${words[cword-1]}"
    # Readline replaces the text after the last word break, so at a trailing
    # break that text is empty. bash keeps a breaking '@' in that text.
    (( is_break )) && prefix="$cur"
    prefix="${prefix%"@"}"
    if [[ "$cur" == -*=* ]]; then
        prev="${cur%%=*}"
        pre="$prev="
        cur="${cur#*=}"
    fi
    _BASE_root 1
    if [[ -n "$pre" ]]; then
        COMPREPLY=( "${COMPREPLY[@]/#/$pre}" )
    fi
    # Readline replaces only the part after its last word break.
    if [[ -n "$prefix" ]]; then
        for i in "${!COMPREPLY[@]}"; do
            COMPREPLY[i]="${COMPREPLY[i]#"$prefix"}"
        done
    fi
    return 0
}

"#;

fn bash(mut cmd: Command) -> String {
    cmd.build();
    let bin = cmd.get_bin_name().unwrap_or(cmd.get_name()).to_owned();
    let base = bin.replace('-', "_");
    let mut out = BASH_PRELUDE
        .replace("BIN", &bin)
        .replace("_BASE", &format!("_{base}"));
    bash_node(&cmd, &base, &[], &mut out);
    out.push_str(&format!("\ncomplete -o default -F _{base} {bin}\n"));
    out
}

/// One PowerShell string expression. `'` doubles inside single quotes; any
/// non-ASCII character becomes a `[char]` code so the script stays ASCII and
/// reads the same when Windows PowerShell 5.1 loads a profile as ANSI (whose
/// code page can decode UTF-8 bytes as the curly quotes PowerShell also ends
/// strings on).
fn ps_quote(text: &str) -> String {
    let mut parts = vec!["''".to_owned()];
    let mut literal = String::new();
    for c in text.chars() {
        if c.is_ascii() {
            if c == '\'' {
                literal.push_str("''");
            } else {
                literal.push(c);
            }
            continue;
        }
        if !literal.is_empty() {
            parts.push(format!("'{literal}'"));
            literal.clear();
        }
        let mut units = [0u16; 2];
        for unit in c.encode_utf16(&mut units) {
            parts.push(format!("[char]0x{unit:04X}"));
        }
    }
    if parts.len() == 1 {
        return format!("'{literal}'");
    }
    if !literal.is_empty() {
        parts.push(format!("'{literal}'"));
    }
    format!("({})", parts.join(" + "))
}

fn ps_list(items: &[String]) -> String {
    format!(
        "@({})",
        items
            .iter()
            .map(|i| ps_quote(i))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn ps_description(text: Option<&clap::builder::StyledStr>) -> String {
    ps_quote(
        &text
            .map(|s| first_sentence(&s.to_string()))
            .unwrap_or_default(),
    )
}

fn powershell_node(cmd: &Command, path: &[String], out: &mut String) {
    let flags = visible_flags(cmd);
    let children = visible_children(cmd);
    out.push_str(&format!(
        "        @{{\n            path = {}\n            flags = @(\n",
        ps_quote(&path.join(" "))
    ));
    for arg in &flags {
        let d = ps_description(arg.get_help());
        for name in flag_names(arg) {
            out.push_str(&format!(
                "                @{{ n = {}; d = {d} }}\n",
                ps_quote(&name)
            ));
        }
    }
    out.push_str("            )\n            opts = @(\n");
    for arg in flags.iter().filter(|a| a.get_action().takes_values()) {
        out.push_str(&format!(
            "                @{{ n = {}; o = ${}; v = {} }}\n",
            ps_list(&flag_names(arg)),
            optional_value(arg),
            ps_list(&possible_values(arg))
        ));
    }
    out.push_str(&format!(
        "            )\n            vals = {}\n            cmds = @(\n",
        ps_list(&leaf_values(cmd))
    ));
    for child in &children {
        let mut child_path = path.to_vec();
        child_path.push(child.get_name().to_owned());
        let d = ps_description(child.get_about());
        for name in command_names(child) {
            out.push_str(&format!(
                "                @{{ n = {}; p = {}; d = {d} }}\n",
                ps_quote(&name),
                ps_quote(&child_path.join(" "))
            ));
        }
    }
    out.push_str("            )\n        }\n");
    for child in children {
        let mut child_path = path.to_vec();
        child_path.push(child.get_name().to_owned());
        powershell_node(child, &child_path, out);
    }
}

const POWERSHELL_WALKER: &str = r#"    $wordToComplete = [string]$wordToComplete
    $byPath = @{}
    foreach ($entry in $nodes) { $byPath[$entry.path] = $entry }
    $node = $byPath['']
    # Words before the one being completed; element 0 is the command itself.
    $prior = @($commandAst.CommandElements | Select-Object -Skip 1 |
        Where-Object { $_.Extent.EndOffset -lt $cursorPosition } |
        ForEach-Object {
            if ($_ -is [System.Management.Automation.Language.StringConstantExpressionAst]) { $_.Value }
            else { $_.Extent.Text }
        })
    $valueOf = $null
    $positional = $false
    for ($i = 0; $i -lt $prior.Count; $i++) {
        $word = $prior[$i]
        if ($word.StartsWith('-')) {
            $opt = @($node.opts | Where-Object { $_.n -contains $word })
            if ($opt.Count -gt 0) {
                if ($i + 1 -lt $prior.Count) {
                    # An optional value is the next word unless that word is a flag, as clap reads it.
                    if (-not $opt[0].o -or -not $prior[$i + 1].StartsWith('-')) { $i++ }
                } elseif (-not $opt[0].o -or $opt[0].v.Count -gt 0) {
                    $valueOf = $opt[0]
                }
            }
            continue
        }
        # A word that names no child is a positional. The node stays where it is,
        # and later options still parse (`file.wav --format j` offers values).
        if ($positional) { continue }
        $child = @($node.cmds | Where-Object { $_.n -eq $word })
        if ($child.Count -eq 0) { $positional = $true; continue }
        $node = $byPath[$child[0].p]
    }
    $ignoreCase = [System.StringComparison]::OrdinalIgnoreCase
    if ($null -ne $valueOf -and -not $wordToComplete.StartsWith('-')) {
        foreach ($v in $valueOf.v) {
            if ($v.StartsWith($wordToComplete, $ignoreCase)) {
                [System.Management.Automation.CompletionResult]::new($v, $v, 'ParameterValue', $v)
            }
        }
        return
    }
    if ($wordToComplete -match '^(-[^=]+)=(.*)$') {
        $name = $Matches[1]
        $rest = $Matches[2]
        foreach ($opt in @($node.opts | Where-Object { $_.n -contains $name })) {
            foreach ($v in $opt.v) {
                if ($v.StartsWith($rest, $ignoreCase)) {
                    [System.Management.Automation.CompletionResult]::new("$name=$v", $v, 'ParameterValue', $v)
                }
            }
        }
        return
    }
    if ($wordToComplete.StartsWith('-')) {
        foreach ($flag in $node.flags) {
            if ($flag.n.StartsWith($wordToComplete, $ignoreCase)) {
                # A CompletionResult refuses an empty tooltip.
                $tip = if ($flag.d) { $flag.d } else { $flag.n }
                [System.Management.Automation.CompletionResult]::new($flag.n, $flag.n, 'ParameterName', $tip)
            }
        }
        return
    }
    foreach ($cmd in $node.cmds) {
        if ($cmd.n.StartsWith($wordToComplete, $ignoreCase)) {
            $tip = if ($cmd.d) { $cmd.d } else { $cmd.n }
            [System.Management.Automation.CompletionResult]::new($cmd.n, $cmd.n, 'Command', $tip)
        }
    }
    foreach ($v in $node.vals) {
        if ($v.StartsWith($wordToComplete, $ignoreCase)) {
            [System.Management.Automation.CompletionResult]::new($v, $v, 'ParameterValue', $v)
        }
    }
"#;

fn powershell(mut cmd: Command) -> String {
    cmd.build();
    let bin = cmd.get_bin_name().unwrap_or(cmd.get_name()).to_owned();
    let mut out = format!(
        "# PowerShell completion for {bin}\n\
         # Generated by `{bin} completions powershell` from the live command tree; do not edit.\n\n\
         Register-ArgumentCompleter -Native -CommandName {bin} -ScriptBlock {{\n"
    );
    out.push_str("    param($wordToComplete, $commandAst, $cursorPosition)\n");
    out.push_str("    # One node per visible command path; '' is the root.\n    $nodes = @(\n");
    powershell_node(&cmd, &[], &mut out);
    out.push_str("    )\n");
    out.push_str(POWERSHELL_WALKER);
    out.push_str("}\n");
    out
}

#[cfg(test)]
#[path = "completions/tests/bash_script_tests.rs"]
mod bash_script_tests;
#[cfg(test)]
#[path = "completions/tests/powershell_script_tests.rs"]
mod powershell_script_tests;
#[cfg(test)]
#[path = "completions/tests/zsh_script_tests.rs"]
mod zsh_script_tests;
