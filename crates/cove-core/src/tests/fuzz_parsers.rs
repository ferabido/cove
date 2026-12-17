//! Fuzz-style targets (E20.9) for the text parsers of the services: names, paths and references, git
//! command lines, resource URIs, commit messages, LFS pointers, mail, remote URLs, OAuth client
//! documents, scopes, keys. Each is fed mutated seeds from `fuzz-corpus/parsers/` for the time budget
//! (`COVE_FUZZ_SECONDS`, default 2 per target). A parser never panics or hangs, and what it accepts keeps
//! the property the rest of the system relies on.

#[path = "../../../../fuzz/kit.rs"]
mod kit;

use std::time::Duration;

fn seeds() -> Vec<Vec<u8>> {
    let seeds = kit::corpus(kit::corpus_dir(env!("CARGO_MANIFEST_DIR"), "parsers"));
    assert!(!seeds.is_empty(), "the corpus of the parsers is missing");
    seeds
}

fn run(name: &str, dictionary: &[&[u8]], target: impl Fn(&str)) {
    kit::run(name, &seeds(), dictionary, Duration::from_secs(1), |input| {
        target(&String::from_utf8_lossy(input));
    });
}

#[test]
fn accepted_names_and_branches_are_safe_in_paths_and_refs() {
    run(
        "names",
        &[b"..", b"/", b".git", b".lock", b"@{", b"\\", b"\0", b"-"],
        |text| {
            if crate::repos::rules::check_name(text).is_ok() {
                assert!(
                    text.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
                    "{text:?}"
                );
                assert!(!text.contains("..") && text != "." && text != "-");
            }
            if crate::repos::rules::check_branch(text).is_ok() {
                assert!(
                    !text.contains("..") && !text.contains("@{") && !text.contains('\\'),
                    "{text:?}"
                );
                assert!(
                    !text.starts_with(['-', '/', '.']) && !text.ends_with(['/', '.']),
                    "{text:?}"
                );
                assert!(text.bytes().all(|b| b >= 0x20 && b != 0x7f), "{text:?}");
            }
        },
    );
}

#[test]
fn accepted_paths_cannot_leave_the_tree() {
    run(
        "paths",
        &[b"..", b"/", b"//", b"./", b"\\", b"\0", b"%2e%2e"],
        |text| {
            if let Ok(path) = crate::code::path_of(text) {
                assert!(!path.starts_with('/') && !path.contains('\0'), "{path:?}");
                assert!(
                    path.split('/').all(|part| part != ".." && part != "."),
                    "{path:?}"
                );
                assert!(!path.contains("//"), "{path:?}");
            }
        },
    );
}

#[test]
fn git_command_lines_and_resource_uris() {
    run(
        "commands",
        &[
            b"git-upload-pack ",
            b"git-receive-pack ",
            b"'",
            b"\"",
            b"\\",
            b" ",
            b"..",
            b"cove://",
            b"?lines=",
        ],
        |text| {
            if let Ok(command) = crate::git_ssh::parse_command(text) {
                for part in [&command.owner, &command.repo] {
                    assert!(
                        !part.is_empty() && !part.contains(['/', '\0', '\\']) && part.as_str() != "..",
                        "{text:?}"
                    );
                }
            }
            let _ = crate::code::parse_resource_uri(text);
        },
    );
}

#[test]
fn commit_and_text_references() {
    run(
        "references",
        &[
            b"#",
            b"fixes ",
            b"closes ",
            b"/",
            b"@",
            b"1",
            b"99999999999999999999",
        ],
        |text| {
            let _ = crate::issues::parse_commit_message(text);
            let _ = crate::issues::refs::parse_references(text);
            let _ = crate::lfs::parse_pointer(text.as_bytes());
            let _ = crate::packages::container::parse_digest(text);
            let _ = crate::wiki::links::parse_link(text);
        },
    );
}

#[test]
fn incoming_mail_never_panics() {
    run(
        "mail",
        &[
            b"\r\n",
            b"=?utf-8?q?",
            b"?=",
            b"boundary=",
            b"--b",
            b"Content-Type: ",
            b"=\r\n",
            b"%",
        ],
        |text| {
            let parsed = crate::mail::incoming::parse_message(text.as_bytes());
            let _ = parsed.header("subject");
        },
    );
}

#[test]
fn remote_urls_keep_credentials_out_of_the_url() {
    run(
        "remotes",
        &[
            b"@",
            b"://",
            b":",
            b"[",
            b"]",
            b"%",
            b"ssh://",
            b"https://",
            b"git@",
            b"\\",
            b" ",
        ],
        |text| {
            for ssh in [false, true] {
                if let Ok(parsed) = crate::mirrors::parse_remote(text, ssh)
                    && !parsed.ssh
                {
                    let url = url::Url::parse(&parsed.url).expect("an accepted URL parses");
                    assert!(
                        url.username().is_empty() && url.password().is_none(),
                        "{text:?} -> {}",
                        parsed.url
                    );
                    assert!(matches!(url.scheme(), "http" | "https" | "git"), "{}", parsed.url);
                    assert!(parsed.guard_url.host().is_some());
                }
            }
        },
    );
}

#[test]
fn oauth_documents_scopes_and_keys() {
    run(
        "oauth",
        &[
            b"{",
            b"}",
            b"\"client_id\"",
            b"\"redirect_uris\"",
            b"[",
            b"javascript:",
            b"http://",
            b" ",
        ],
        |text| {
            let _ = crate::oauth::clients::parse_metadata_document(text, text.as_bytes());
            let _ =
                crate::oauth::clients::parse_metadata_document("https://c.example/m.json", text.as_bytes());
            let _ = crate::ssh_keys::parse::parse_line(text);
        },
    );
}
