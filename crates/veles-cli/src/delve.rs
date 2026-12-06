//! `veles delve status|join|profile` — the bot's standing in Delvetown
//! from the command line (PLAN-delve-town.md §4.2, T2), over the running
//! gateway's desktop API (the same loopback client and bearer token as
//! `veles plugins` / `veles tcl`).
//!
//! The CLI is a thin loopback call: it mints a scratch session, runs the
//! `/delve` shared command through `POST /api/command` (the owner surface,
//! no principal — the command's `Cap::All` gate gives the owner's answer),
//! prints the answer, and deletes the scratch session. The byte-moving
//! lives in the atproto plugin's `delve.*` services; the CLI never reads
//! the invite into its own logs (it passes the file path to the command,
//! which reads it).

use serde_json::Value;

use crate::tclrepl::{describe, http_request};

/// One desktop-API call, JSON in/out. A non-2xx is the body's `error`.
fn call(method: &str, path: &str, body: Option<&str>) -> Result<Value, String> {
    let (status, resp) = http_request(method, path, body)?;
    let v: Value = serde_json::from_str(&resp).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        return Err(v["error"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| describe(status, &resp)));
    }
    Ok(v)
}

/// Run one `/delve …` line through a scratch session and return its answer.
/// The session is created, the command run, and the session deleted even
/// when the command errors (the delete is best-effort, never masks the
/// answer).
fn run_delve(line: &str) -> Result<String, String> {
    let created = call(
        "POST",
        "/api/sessions/new",
        Some(r#"{"title":"veles delve (scratch)"}"#),
    )?;
    let sid = created["session_id"]
        .as_str()
        .ok_or("the gateway's sessions/new answer carried no session_id")?
        .to_string();

    let body = serde_json::json!({ "session_id": sid, "command": line }).to_string();
    let answered = call("POST", "/api/command", Some(&body));

    // Delete the scratch session whatever the command answered.
    let _ = call("DELETE", &format!("/api/sessions/{sid}"), None);

    let v = answered?;
    if v["handled"] != Value::Bool(true) {
        return Err(format!(
            "the gateway did not handle `{line}` (is the atproto-cmd module loaded?)"
        ));
    }
    Ok(v["text"].as_str().unwrap_or_default().to_string())
}

/// `veles delve status` — membership, label, Town profile, principal pair.
pub fn status() -> anyhow::Result<()> {
    println!(
        "{}",
        run_delve("/delve status").map_err(anyhow::Error::msg)?
    );
    Ok(())
}

/// `veles delve join --invite-file <file>` — the invite is read from the
/// file by the command, never echoed here. `/delve` takes the rest of the
/// line after the flag, so a path with spaces survives the transport.
///
/// The path is canonicalized to an ABSOLUTE one before it is sent: the
/// gateway reads the file from ITS working directory, not the CLI's, so a
/// relative path would fail or read a different file. A missing file is a
/// clear error here, before any session is created.
pub fn join(invite_file: &str) -> anyhow::Result<()> {
    let line = join_line(invite_file)?;
    println!("{}", run_delve(&line).map_err(anyhow::Error::msg)?);
    Ok(())
}

/// Build the `/delve join …` line, canonicalizing the invite path. Factored
/// out so the path resolution is testable without the HTTP side.
fn join_line(invite_file: &str) -> anyhow::Result<String> {
    if invite_file.trim().is_empty() {
        anyhow::bail!("usage: veles delve join --invite-file <file>");
    }
    let abs = std::fs::canonicalize(invite_file).map_err(|e| {
        anyhow::anyhow!(
            "cannot read the invite file {invite_file}: {e} (the gateway reads it \
                         from its own working directory, so the path must exist and resolve here)"
        )
    })?;
    Ok(format!(
        "/delve join --invite-file {}",
        abs.to_string_lossy()
    ))
}

/// `veles delve profile` — write the Town profile from config + bot label.
pub fn profile() -> anyhow::Result<()> {
    println!(
        "{}",
        run_delve("/delve profile").map_err(anyhow::Error::msg)?
    );
    Ok(())
}

/// `veles delve oauth <status|metadata|begin|login|finish>` — the bot's one-time
/// OAuth consent (the operator door that unlocks Spaces). `finish` takes
/// `--redirect-file <file>`: the full redirect address the callback page
/// shows (single-use), read from the file by the command, never echoed
/// here. The path is canonicalized to absolute (the gateway reads it from
/// its own working directory), the invite pattern.
pub fn oauth(verb: &str, redirect_file: Option<&str>) -> anyhow::Result<()> {
    let line = oauth_line(verb, redirect_file)?;
    println!("{}", run_delve(&line).map_err(anyhow::Error::msg)?);
    Ok(())
}

/// Build the `/delve oauth …` line. `finish` requires a readable redirect
/// file, canonicalized to absolute before it is sent; a missing file is a
/// clear error here, before any session is created.
fn oauth_line(verb: &str, redirect_file: Option<&str>) -> anyhow::Result<String> {
    match verb {
        "status" | "metadata" | "begin" | "login" => Ok(format!("/delve oauth {verb}")),
        "finish" => {
            let file = redirect_file.unwrap_or("");
            if file.trim().is_empty() {
                anyhow::bail!(
                    "usage: veles delve oauth finish --redirect-file <file> \
                     (the full redirect address the callback page shows, single-use)"
                );
            }
            let abs = std::fs::canonicalize(file).map_err(|e| {
                anyhow::anyhow!(
                    "cannot read the redirect file {file}: {e} (the gateway reads it \
                     from its own working directory, so the path must exist and resolve here)"
                )
            })?;
            Ok(format!(
                "/delve oauth finish --redirect-file {}",
                abs.to_string_lossy()
            ))
        }
        other => anyhow::bail!(
            "unknown oauth verb {other:?} — try: status, metadata, begin, login, finish --redirect-file <file>"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A non-canonical invite path reaches /delve as a clean ABSOLUTE one:
    /// the gateway reads the file from its own working directory, so the
    /// CLI canonicalizes before sending. A `./`-prefixed path carries a
    /// relative component canonicalize must resolve away (no cwd change,
    /// so the test does not race its siblings).
    #[test]
    fn a_relative_invite_path_is_canonicalized_to_absolute() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("invite.txt");
        std::fs::write(&path, "CODE\n").unwrap();
        let dotted = format!("{}/./invite.txt", dir.path().to_string_lossy());
        let line = join_line(&dotted).expect("path resolves");
        let sent = line.strip_prefix("/delve join --invite-file ").unwrap();
        assert!(
            std::path::Path::new(sent).is_absolute(),
            "the path sent must be absolute: {line}"
        );
        assert!(
            !sent.contains("/./"),
            "the relative component is resolved: {line}"
        );
        assert_eq!(
            std::fs::canonicalize(sent).unwrap(),
            std::fs::canonicalize(&path).unwrap(),
            "the absolute path names the same file"
        );
    }

    /// A missing file is a clear error from the CLI, before any session.
    #[test]
    fn a_missing_invite_file_errors_before_any_session() {
        let err = join_line("/nonexistent/delve-invite-xyz.txt").unwrap_err();
        assert!(
            err.to_string().contains("cannot read the invite file"),
            "{err}"
        );
    }

    /// An empty path answers usage.
    #[test]
    fn an_empty_invite_path_answers_usage() {
        let err = join_line("   ").unwrap_err();
        assert!(err.to_string().contains("usage"), "{err}");
    }

    /// The oauth status/metadata/begin verbs build a clean /delve line.
    #[test]
    fn oauth_verbs_build_the_line() {
        assert_eq!(oauth_line("status", None).unwrap(), "/delve oauth status");
        assert_eq!(
            oauth_line("metadata", None).unwrap(),
            "/delve oauth metadata"
        );
        assert_eq!(oauth_line("begin", None).unwrap(), "/delve oauth begin");
    }

    /// finish canonicalizes the redirect path to absolute (the gateway
    /// reads it from its own working directory).
    #[test]
    fn oauth_finish_canonicalizes_the_redirect_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("redirect.txt");
        std::fs::write(&path, "https://x/oauth/callback?code=C&state=S\n").unwrap();
        let dotted = format!("{}/./redirect.txt", dir.path().to_string_lossy());
        let line = oauth_line("finish", Some(&dotted)).expect("path resolves");
        let sent = line
            .strip_prefix("/delve oauth finish --redirect-file ")
            .unwrap();
        assert!(std::path::Path::new(sent).is_absolute(), "{line}");
        assert!(!sent.contains("/./"), "{line}");
        // The redirect ADDRESS is never in the line — only the path.
        assert!(!line.contains("code=C"), "the address is not in the line");
    }

    /// finish with a missing file errors before any session; no file gives
    /// usage; an unknown verb is named.
    #[test]
    fn oauth_finish_bad_file_and_unknown_verb() {
        let err = oauth_line("finish", Some("/nonexistent/redirect-xyz.txt")).unwrap_err();
        assert!(
            err.to_string().contains("cannot read the redirect file"),
            "{err}"
        );
        let err = oauth_line("finish", None).unwrap_err();
        assert!(err.to_string().contains("usage"), "{err}");
        let err = oauth_line("bogus", None).unwrap_err();
        assert!(err.to_string().contains("unknown oauth verb"), "{err}");
    }
}
