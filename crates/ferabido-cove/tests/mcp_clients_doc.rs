//! The client snippets of `docs/mcp/clients.md` (E03.6) work with this binary: every JSON server entry
//! and every `claude mcp add` line that starts `ferabido-cove` names arguments its command line accepts (an
//! `mcp` subcommand in one of the two modes), every `ferabido-cove` line parses, and every URL is the MCP
//! endpoint.

use std::path::PathBuf;

use clap::Parser;
use ferabido_cove::cli::{Cli, Command};
use serde_json::Value;

fn clients_md() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/mcp/clients.md");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The fenced code blocks of a Markdown text: (language, content).
fn code_blocks(markdown: &str) -> Vec<(String, String)> {
    let mut blocks = Vec::new();
    let mut open: Option<(String, String)> = None;
    for line in markdown.lines() {
        match (&mut open, line.trim_start().strip_prefix("```")) {
            (None, Some(lang)) => open = Some((lang.trim().to_owned(), String::new())),
            (Some(_), Some(_)) => blocks.push(open.take().unwrap()),
            (Some((_, body)), None) => {
                body.push_str(line);
                body.push('\n');
            }
            (None, None) => {}
        }
    }
    assert!(open.is_none(), "an unclosed code block");
    blocks
}

/// Splits a shell line into words (quotes and backslashes as the shell reads them), up to the first
/// unquoted `|`, `>`, `;` or `&`.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let w = word.get_or_insert_with(String::new);
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    w.push(c);
                }
            }
            '"' => {
                let w = word.get_or_insert_with(String::new);
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => w.extend(chars.next()),
                        c => w.push(c),
                    }
                }
            }
            '\\' => word.get_or_insert_with(String::new).extend(chars.next()),
            '|' | '>' | ';' | '&' => break,
            c if c.is_whitespace() => words.extend(word.take()),
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    words
}

/// What the snippets name.
#[derive(Default)]
struct Checked {
    local: usize,
    bridge: usize,
    http: usize,
    commands: usize,
}

/// `ferabido-cove` with `args` is accepted by the command line and is `mcp` in one of its modes.
fn check_stdio(checked: &mut Checked, command: &str, args: &[String], snippet: &str) {
    assert!(
        command == "ferabido-cove" || command.ends_with("/ferabido-cove"),
        "the command is not ferabido-cove in: {snippet}"
    );
    let cli = Cli::try_parse_from(std::iter::once("ferabido-cove".to_owned()).chain(args.iter().cloned()))
        .unwrap_or_else(|e| panic!("ferabido-cove refuses {args:?} of {snippet}:\n{e}"));
    let Some(Command::Mcp(mcp)) = cli.command else {
        panic!("not `ferabido-cove mcp` in: {snippet}");
    };
    if mcp.local {
        checked.local += 1;
    } else {
        let url = mcp.url.expect("--url without --local");
        check_url(&url, snippet);
        assert!(
            mcp.token_file.is_some(),
            "a bridge snippet without --token-file: {snippet}"
        );
        checked.bridge += 1;
    }
}

/// `url` is the MCP endpoint of an instance.
fn check_url(url: &str, snippet: &str) {
    assert!(
        (url.starts_with("https://") || url.starts_with("http://")) && url.ends_with(cove_mcp::MCP_PATH),
        "{url} is not an MCP endpoint (<server>/mcp) in: {snippet}"
    );
}

/// One server entry of a client configuration.
fn check_server(checked: &mut Checked, server: &Value, snippet: &str) {
    if let Some(command) = server.get("command") {
        let args: Vec<String> = server["args"]
            .as_array()
            .map(|args| args.iter().map(|a| a.as_str().unwrap().to_owned()).collect())
            .unwrap_or_default();
        check_stdio(checked, command.as_str().unwrap(), &args, snippet);
    } else {
        let url = server["url"]
            .as_str()
            .unwrap_or_else(|| panic!("neither command nor url: {snippet}"));
        check_url(url, snippet);
        let authorization = server["headers"]["Authorization"].as_str().unwrap_or_default();
        assert!(
            authorization.starts_with("Bearer "),
            "an HTTP server without a bearer token: {snippet}"
        );
        checked.http += 1;
    }
}

/// `claude mcp add [options] <name> <url>` or `claude mcp add [options] <name> -- <command> [args]`.
fn check_claude_add(checked: &mut Checked, words: &[String], line: &str) {
    let mut positionals = Vec::new();
    let mut transport = "stdio".to_owned();
    let mut headers = Vec::new();
    let mut rest = words.iter();
    while let Some(word) = rest.next() {
        match word.as_str() {
            "--" => break,
            "-t" | "--transport" => transport = rest.next().expect("a transport").clone(),
            "-H" | "--header" => headers.push(rest.next().expect("a header").clone()),
            "-s" | "--scope" | "-e" | "--env" | "--client-id" | "--callback-port" => {
                rest.next();
            }
            option if option.starts_with('-') => panic!("an option the check does not know: {line}"),
            positional => positionals.push(positional.to_owned()),
        }
    }
    let after_dashes: Vec<String> = rest.cloned().collect();
    if transport == "http" {
        assert_eq!(positionals.len(), 2, "name and URL: {line}");
        check_url(&positionals[1], line);
        // Without a header the client signs in with OAuth; with one it must be a bearer token.
        assert!(
            headers.is_empty() || headers.iter().any(|h| h.starts_with("Authorization: Bearer ")),
            "a header that is no bearer token: {line}"
        );
        checked.http += 1;
    } else {
        assert_eq!(positionals.len(), 1, "a name, then `--` and the command: {line}");
        let (command, args) = after_dashes.split_first().expect("a command after --");
        check_stdio(checked, command, args, line);
    }
}

#[test]
fn the_client_snippets_name_what_the_binary_accepts() {
    let mut checked = Checked::default();
    for (lang, body) in code_blocks(&clients_md()) {
        match lang.as_str() {
            "json" => {
                let config: Value =
                    serde_json::from_str(&body).unwrap_or_else(|e| panic!("not JSON ({e}):\n{body}"));
                let servers = config["mcpServers"]
                    .as_object()
                    .unwrap_or_else(|| panic!("no mcpServers:\n{body}"));
                for server in servers.values() {
                    check_server(&mut checked, server, &body);
                }
            }
            "sh" => {
                for line in body.lines() {
                    let words = shell_words(line);
                    match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                        ["claude", "mcp", "add", ..] => check_claude_add(&mut checked, &words[3..], line),
                        ["claude", "mcp", "add-json", _name, json] => {
                            let server: Value = serde_json::from_str(json)
                                .unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
                            check_server(&mut checked, &server, line);
                        }
                        ["ferabido-cove", ..] => {
                            Cli::try_parse_from(&words)
                                .unwrap_or_else(|e| panic!("ferabido-cove refuses {line}:\n{e}"));
                            checked.commands += 1;
                        }
                        ["npx", ..] => {
                            for url in words.iter().filter(|w| w.contains("://")) {
                                check_url(url, line);
                            }
                        }
                        _ => {}
                    }
                }
            }
            other => panic!("a code block in {other:?}: the check reads json and sh"),
        }
    }
    // Every way of connecting is shown at least twice (Claude Code and another client).
    assert!(
        checked.local >= 2,
        "local administrator snippets: {}",
        checked.local
    );
    assert!(checked.bridge >= 2, "bridge snippets: {}", checked.bridge);
    assert!(checked.http >= 2, "HTTP snippets: {}", checked.http);
    assert!(
        checked.commands >= 2,
        "ferabido-cove command lines: {}",
        checked.commands
    );
}

#[test]
fn shell_words_follow_the_quotes() {
    assert_eq!(
        shell_words(r#"claude mcp add-json x '{"a":"b c"}' --header "Authorization: Bearer \"t\"" | jq"#),
        [
            "claude",
            "mcp",
            "add-json",
            "x",
            r#"{"a":"b c"}"#,
            "--header",
            r#"Authorization: Bearer "t""#
        ]
    );
}

#[test]
fn the_claude_code_hint_of_the_banner_is_a_checked_snippet() {
    let hint = ferabido_cove::mcp::claude_code_hint("http://localhost:3000");
    let mut checked = Checked::default();
    let words = shell_words(&hint);
    check_claude_add(&mut checked, &words[3..], &hint);
    assert_eq!(checked.http, 1);
}
