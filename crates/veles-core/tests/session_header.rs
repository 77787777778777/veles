//! `ProviderEntry.session_headers`: what a provider that wants a session
//! id receives, against a local server.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use veles_core::config::ProviderEntry;
use veles_core::providers::{
    build_client, wire_session_id, CacheMode, ChatMessage, ChatRequest, UserAgentProfile,
};

fn request() -> ChatRequest {
    ChatRequest {
        model: "m1".to_string(),
        messages: vec![ChatMessage::user("hi")],
        tools: vec![],
        reasoning_effort: None,
        stream: false,
        replay_reasoning: false,
        cache_mode: CacheMode::Auto,
        extra_body: None,
        thread: None,
    }
}

/// A server that records each request's head and refuses it.
async fn server() -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    veles_core::rt::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 4096];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&buf[..n]);
            }
            let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
            let head = head.split("\r\n\r\n").next().unwrap().to_string() + "\r\n";
            let _ = tx.send(head);
            let _ = sock
                .write_all(
                    b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
        }
    });
    (url, rx)
}

#[tokio::test]
async fn session_headers_carry_a_neutral_id_of_the_session() {
    let (url, mut rx) = server().await;
    let ua = UserAgentProfile::veles();
    // A session id that spells something out, as `device:<name>` does.
    let session = "device:someones-phone";
    let id = wire_session_id(session);
    assert_eq!(id, wire_session_id(session));
    assert_ne!(id, wire_session_id("device:another"));
    assert!(id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit()));

    for (provider, names, mode) in [
        ("commandcode", &["CommandCode-Session-Id"][..], ""),
        ("opencode-go", &["x-opencode-session"][..], ""),
        ("both-responses", &["x-one", "x-two"][..], "responses"),
        ("vercel", &[][..], ""),
        ("ordinary", &[][..], ""),
    ] {
        let entry = ProviderEntry {
            name: provider.into(),
            base_url: url.clone(),
            api_mode: mode.into(),
            session_headers: names.iter().map(|n| n.to_string()).collect(),
            ..Default::default()
        };
        let mut client = build_client(&entry, "k", &ua).unwrap();
        client.set_session(session);
        // Twice without streaming and once with: a retry and the two
        // request shapes of a session.
        let mut heads = Vec::new();
        for _ in 0..2 {
            let _ = client.chat(&request(), provider).await;
            heads.push(rx.recv().await.unwrap());
        }
        let _ = client.chat_stream(&request(), provider, None, |_| {}).await;
        heads.push(rx.recv().await.unwrap());

        for head in heads {
            eprintln!("--- {provider} ---\n{}", head.replace('\r', ""));
            assert!(!head.contains("someones-phone"), "{head}");
            for name in names {
                let line = format!("\r\n{}: {id}\r\n", name.to_ascii_lowercase());
                assert!(head.contains(&line), "{provider}: {head}");
            }
            if names.is_empty() {
                assert!(!head.contains("session") && !head.contains(&id), "{head}");
            }
        }
    }
}
