//! An app-started brain must prove it holds the owner token before the client
//! sends it anything or acts on anything it says.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use freefall_client_core::fakes;
use freefall_client_core::owner::{APP_ROLE, BRAIN_ROLE, new_token, owner_proof};
use freefall_client_core::session::UNVERIFIED_BRAIN;
use freefall_client_core::transport::{Incoming, Transport};
use freefall_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const T: Duration = Duration::from_millis(200);

fn envelope(kind: &str, data: Value) -> Incoming {
    Incoming::Text(json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data}).to_string())
}

fn created(proof: Option<String>) -> Incoming {
    let mut data = json!({"session": "s_1", "brain": "freefall/0.2"});
    if let Some(p) = proof {
        data["owner_proof"] = json!(p);
    }
    envelope("session.created", data)
}

type OnCreate = Box<dyn FnMut(&Value) -> Vec<Incoming>>;

/// Incoming messages on the wire and the replies a scripted brain sends when
/// the client's first session.create arrives.
struct Wire {
    sent: Vec<String>,
    binaries: usize,
    incoming: VecDeque<Incoming>,
    on_create: Option<OnCreate>,
    close_after_create: bool,
}

struct Scripted(Rc<RefCell<Wire>>);

impl Transport for Scripted {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        let mut w = self.0.borrow_mut();
        w.sent.push(text.clone());
        if w.sent.len() == 1 {
            let parsed: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            if let Some(mut on_create) = w.on_create.take() {
                for reply in on_create(&parsed) {
                    w.incoming.push_back(reply);
                }
            }
            if w.close_after_create {
                w.incoming.push_back(Incoming::Closed);
            }
        }
        Ok(())
    }
    fn send_binary(&mut self, _bytes: Vec<u8>) -> Result<(), String> {
        self.0.borrow_mut().binaries += 1;
        Ok(())
    }
    fn recv(&mut self, _timeout: Duration) -> Result<Option<Incoming>, String> {
        Ok(self.0.borrow_mut().incoming.pop_front())
    }
}

fn client(on_create: impl FnMut(&Value) -> Vec<Incoming> + 'static) -> (Client<Scripted>, Rc<RefCell<Wire>>) {
    let wire = Rc::new(RefCell::new(Wire {
        sent: Vec::new(),
        binaries: 0,
        incoming: VecDeque::new(),
        on_create: Some(Box::new(on_create)),
        close_after_create: false,
    }));
    let (backends, _handles) = fakes::backends(None);
    let cfg = ClientConfig::new("freefall-test/0.1");
    (Client::new(cfg, Scripted(wire.clone()), backends), wire)
}

#[test]
fn session_create_carries_a_proof_never_the_token() {
    let token = new_token().unwrap();
    let t = token.clone();
    let (mut c, wire) = client(move |create| {
        let data = &create["data"];
        let nonce = data["owner_nonce"].as_str().unwrap();
        assert_eq!(nonce.len(), 64);
        assert!(nonce.chars().all(|ch| ch.is_ascii_alphanumeric()));
        assert_eq!(data["owner_proof"], json!(owner_proof(t.as_str(), APP_ROLE, nonce)));
        assert!(data.get("owner_token").is_none(), "the raw token is never sent");
        vec![created(Some(owner_proof(t.as_str(), BRAIN_ROLE, nonce)))]
    });
    let created = c.start_with_owner(Duration::from_secs(1), Some(&token)).unwrap();
    assert_eq!(created.session, "s_1");
    assert_eq!(c.session.as_deref(), Some("s_1"));
    let wire = wire.borrow();
    assert_eq!(wire.sent.len(), 1);
    assert!(
        !wire.sent[0].contains(token.as_str()),
        "the token itself never crosses the socket"
    );
    assert_eq!(wire.binaries, 0);
}

#[test]
fn a_brain_without_the_proof_gets_no_reply_and_runs_nothing() {
    let token = new_token().unwrap();
    let factory = || -> Vec<Incoming> {
        vec![
            envelope(
                "computer.commands",
                json!({"cmds": [{"cmd_id": "early", "line": "wait 0", "mode": "dry-run"}]}),
            ),
            envelope(
                "confirm.request",
                json!({"confirm_id": "cf1", "summary": "type \"x\"", "countdown_s": 3}),
            ),
            envelope("ax.query", json!({"query_id": "q1"})),
        ]
    };
    let other_nonce = "a".repeat(64);
    let bad: Vec<Option<String>> = vec![
        None,
        Some("0".repeat(64)),
        Some(owner_proof(&"f".repeat(64), BRAIN_ROLE, &other_nonce)),
        Some(owner_proof(&"f".repeat(64), APP_ROLE, &other_nonce)),
    ];
    for proof in bad {
        let mut replies = factory();
        replies.push(created(proof));
        replies.push(envelope(
            "computer.commands",
            json!({"cmds": [{"cmd_id": "later", "line": "wait 0", "mode": "dry-run"}]}),
        ));
        let (mut c, wire) = client(move |_| replies.clone());
        let err = c.start_with_owner(Duration::from_secs(1), Some(&token)).unwrap_err();
        assert_eq!(err, UNVERIFIED_BRAIN);
        assert!(c.stopped());
        assert!(c.session.is_none());
        assert!(c.results.is_empty());
        // Nothing but session.create went out: no confirm reply, no AX
        // result, no command result. Sending and capturing stay refused.
        assert_eq!(wire.borrow().sent.len(), 1, "only session.create");
        assert!(c.send_text("hello").is_err());
        assert!(c.send_frames_held(Some("held")).is_err());
        assert!(c.capture_once().is_ok_and(|sent| !sent));
        assert_eq!(wire.borrow().sent.len(), 1);
        assert_eq!(wire.borrow().binaries, 0);
    }
}

#[test]
fn an_owner_session_times_out_with_a_clear_message_and_sends_only_create() {
    let token = new_token().unwrap();
    let (mut c, wire) = client(|_| Vec::new());
    let err = c.start_with_owner(Duration::from_millis(30), Some(&token)).unwrap_err();
    assert!(err.contains("did not answer in time"), "{err}");
    assert!(c.session.is_none());
    assert!(c.send_text("secret").is_err());
    assert_eq!(wire.borrow().sent.len(), 1);
}

#[test]
fn a_listener_that_closes_before_proving_gets_nothing() {
    let token = new_token().unwrap();
    let wire = Rc::new(RefCell::new(Wire {
        sent: Vec::new(),
        binaries: 0,
        incoming: VecDeque::new(),
        on_create: None,
        close_after_create: true,
    }));
    let (backends, _handles) = fakes::backends(None);
    let mut c = Client::new(ClientConfig::new("freefall-test/0.1"), Scripted(wire.clone()), backends);
    let err = c.start_with_owner(Duration::from_secs(1), Some(&token)).unwrap_err();
    assert!(err.contains("before it proved"), "{err}");
    assert_eq!(wire.borrow().sent.len(), 1);
    assert!(c.session.is_none());
}

#[test]
fn a_brain_the_user_started_needs_no_proof() {
    let (mut c, wire) = client(|create| {
        assert!(create["data"].get("owner_nonce").is_none());
        assert!(create["data"].get("owner_proof").is_none());
        vec![created(None)]
    });
    let created = c.start(Duration::from_secs(1)).unwrap();
    assert_eq!(created.session, "s_1");
    c.send_text("hello").unwrap();
    let wire = wire.borrow();
    assert_eq!(wire.sent.len(), 2);
    let second: Value = serde_json::from_str(&wire.sent[1]).unwrap();
    assert_eq!(second["type"], "input.text.append");
}

#[test]
fn a_second_session_created_is_ignored() {
    let token = new_token().unwrap();
    let t = token.clone();
    let (mut c, _wire) = client(move |create| {
        let nonce = create["data"]["owner_nonce"].as_str().unwrap();
        let good = owner_proof(t.as_str(), BRAIN_ROLE, nonce);
        vec![
            created(Some(good)),
            envelope("session.created", json!({"session": "s_2", "brain": "other"})),
        ]
    });
    c.start_with_owner(Duration::from_secs(1), Some(&token)).unwrap();
    assert_eq!(c.session.as_deref(), Some("s_1"));
    let _ = c.pump(T).unwrap();
    assert_eq!(c.session.as_deref(), Some("s_1"));
}
