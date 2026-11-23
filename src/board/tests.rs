use super::*;
use std::{collections::BTreeMap, path::Path};

fn on() -> State {
    let mut state = State::default();
    state.board.on = true;
    state
}

fn ask(n: u32) -> AskId {
    AskId(n)
}

fn events(state: &State, id: AskId) -> Vec<Event> {
    state
        .thread(id)
        .unwrap()
        .into_iter()
        .map(|e| e.entry.event.clone())
        .collect()
}

fn order(state: &State) -> Vec<(String, usize)> {
    state
        .ask_views(AskFilter::All)
        .unwrap()
        .iter()
        .map(|v| (v.ask.id.to_string(), v.depth))
        .collect()
}

fn choices() -> Vec<Choice> {
    ["Ship", "Wait"]
        .map(|label| Choice {
            label: label.into(),
            reason: format!("because {label}"),
        })
        .to_vec()
}

#[test]
fn ids_read_either_case_and_print_uppercase() {
    assert_eq!("a7".parse::<AskId>().unwrap(), AskId(7));
    assert_eq!(QuestionId(2).to_string(), "Q2");
    assert_eq!(serde_json::to_value(AskId(3)).unwrap(), "A3");
    for bad in ["A0", "Q3", "3", "A", "Ax"] {
        let error = bad.parse::<AskId>().unwrap_err().to_string();
        assert!(error.contains("kitchen ask list"), "{error}");
    }
}

#[test]
fn asks_nest_rank_move_and_refuse_loops() {
    let mut s = on();
    for (title, parent, rank) in [
        ("ship", None, None),
        ("test", Some(ask(1)), None),
        ("fix", Some(ask(1)), Some(1)),
        ("docs", None, Some(1)),
    ] {
        s.create_ask(title, parent, rank, Source::HeadChef).unwrap();
    }
    let tree = |s: &State| {
        order(s)
            .into_iter()
            .map(|(id, depth)| format!("{}{id}", " ".repeat(depth)))
            .collect::<Vec<_>>()
            .join(",")
    };
    assert_eq!(tree(&s), "A4,A1, A3, A2");

    // A move appends at the end of the new siblings; a rank reorders them.
    let move_to = |parent| AskChanges {
        parent: Some(parent),
        ..Default::default()
    };
    s.update_ask(ask(2), &move_to(None)).unwrap();
    assert_eq!(tree(&s), "A4,A1, A3,A2");
    s.update_ask(
        ask(2),
        &AskChanges {
            rank: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(tree(&s), "A2,A4,A1, A3");
    let ranks: Vec<_> = s
        .board
        .asks
        .iter()
        .filter(|a| a.parent.is_none())
        .map(|a| (a.id.0, a.rank))
        .collect();
    assert_eq!(ranks, [(1, 3), (2, 1), (4, 2)]);

    for (id, parent) in [(1, 3), (1, 1)] {
        let error = s
            .update_ask(ask(id), &move_to(Some(ask(parent))))
            .unwrap_err()
            .to_string();
        assert!(error.contains("loop"), "{error}");
    }
    let error = s
        .create_ask("late", None, Some(9), Source::HeadChef)
        .unwrap_err()
        .to_string();
    assert!(error.contains("use 1 to 4"), "{error}");
    assert_eq!(tree(&s), "A2,A4,A1, A3");
    assert_eq!(
        events(&s, ask(2)),
        [
            Event::AskCreated {
                title: "test".into(),
                source: Source::HeadChef,
                parent: Some(ask(1)),
            },
            Event::AskMoved { parent: None },
            Event::AskRanked { rank: 1 },
        ]
    );
}

#[test]
fn ask_ids_are_never_reused_and_setters_already_applied_record_nothing() {
    let mut s = on();
    s.create_ask("one", None, None, Source::HeadChef).unwrap();
    let done = AskChanges {
        title: Some("one".into()),
        state: Some(StateChange::Done),
        ..Default::default()
    };
    s.update_ask(ask(1), &done).unwrap();
    s.update_ask(ask(1), &done).unwrap();
    assert_eq!(events(&s, ask(1)).len(), 2);
    let error = s
        .create_ask("child", Some(ask(1)), None, Source::HeadChef)
        .unwrap_err()
        .to_string();
    assert!(error.contains("--reopen"), "{error}");
    let reopen = AskChanges {
        state: Some(StateChange::Reopen),
        ..Default::default()
    };
    s.update_ask(ask(1), &reopen).unwrap();
    assert_eq!(
        s.create_ask("two", None, None, Source::HeadChef).unwrap(),
        ask(2)
    );
}

#[test]
fn questions_are_answered_once_and_withdrawn_when_their_ask_is_dropped() {
    let mut s = on();
    s.create_ask("ship", None, None, Source::HeadChef).unwrap();
    for (options, recommend, wanted) in [
        (choices()[..1].to_vec(), 1, "at least two options"),
        (choices(), 3, "use 1 to 2"),
    ] {
        let error = s
            .file_question(ask(1), "when?", options, recommend)
            .unwrap_err()
            .to_string();
        assert!(error.contains(wanted), "{error}");
    }
    let q1 = s.file_question(ask(1), "when?", choices(), 1).unwrap();
    let q2 = s.file_question(ask(1), "where?", choices(), 2).unwrap();
    assert_eq!((q1, q2), (QuestionId(1), QuestionId(2)));
    assert!(s.ask_view(ask(1)).unwrap().waiting);

    // Recorded from chat: no message goes back to the sous, and a repeat changes nothing.
    assert_eq!(
        s.answer_question(q1, &Reply::Choice(2), Via::Chat).unwrap(),
        None
    );
    s.answer_question(q1, &Reply::Choice(2), Via::Chat).unwrap();
    let error = s
        .answer_question(q1, &Reply::Text("later".into()), Via::Chat)
        .unwrap_err()
        .to_string();
    assert!(error.contains("already answered (Wait)"), "{error}");
    assert!(s.withdraw_question(q1, None).is_err());
    let answer = s.board.question(q1).unwrap().answer.clone().unwrap();
    assert_eq!((answer.choice, answer.text.as_str()), (Some(2), "Wait"));

    s.update_ask(
        ask(1),
        &AskChanges {
            state: Some(StateChange::Drop("not needed".into())),
            ..Default::default()
        },
    )
    .unwrap();
    let q2 = s.board.question(q2).unwrap();
    assert_eq!(q2.state, QuestionState::Withdrawn);
    assert_eq!(q2.reason.as_deref(), Some("ask A1 is dropped"));
    assert!(!s.ask_view(ask(1)).unwrap().waiting);
    assert!(s.ask_views(AskFilter::Open).unwrap().is_empty());
    let thread = events(&s, ask(1));
    assert_eq!(
        thread[thread.len() - 2..],
        [
            Event::QuestionWithdrawn {
                question: QuestionId(2),
                reason: Some("ask A1 is dropped".into()),
            },
            Event::AskDropped {
                reason: "not needed".into()
            },
        ]
    );
}

#[test]
fn a_board_answer_and_a_head_chef_message_each_queue_one_message_to_the_sous() {
    let mut s = on();
    s.create_ask("ship", None, None, Source::HeadChef).unwrap();
    let q = s.file_question(ask(1), "when?", choices(), 1).unwrap();
    let answer = s
        .answer_question(q, &Reply::Choice(1), Via::Board)
        .unwrap()
        .unwrap();
    let message = s
        .post(ask(1), Author::HeadChef, "also update the docs")
        .unwrap()
        .unwrap();
    let to_sous: Vec<_> = s
        .tickets
        .iter()
        .map(|t| (t.id.as_str(), t.cook.as_str(), t.head_chef, t.ask))
        .collect();
    assert_eq!(
        to_sous,
        [
            (answer.as_str(), "sous", true, Some(ask(1))),
            (message.as_str(), "sous", true, Some(ask(1))),
        ]
    );
    assert_eq!(
        s.tickets[0].text,
        "Answer to question Q1 (when?): option 1, Ship"
    );
    let view = s.ask_view(ask(1)).unwrap();
    assert!(view.owed);
    assert!(view.tickets.is_empty(), "messages are not work tickets");
    // A message's thread entry stands for its ticket; no ticket event is recorded for it.
    assert!(
        !events(&s, ask(1))
            .iter()
            .any(|e| matches!(e, Event::TicketQueued { .. }))
    );
    // Sending the same answer again names the first answer's message.
    assert_eq!(
        s.answer_question(q, &Reply::Choice(1), Via::Board).unwrap(),
        Some(answer.clone())
    );
    assert_eq!(s.tickets.len(), 2);

    // The thread shows each message's delivery from its ticket: in flight until the sous's
    // prompt names it, uncertain once a restart has given up on it.
    let delivery = |s: &State| -> Vec<_> {
        s.thread(ask(1))
            .unwrap()
            .iter()
            .filter_map(|e| e.delivery)
            .collect()
    };
    assert_eq!(delivery(&s), [Delivery::Queued, Delivery::Queued]);
    s.tickets[0].status = "delivering".into();
    s.tickets[1].status = "completed".into();
    assert_eq!(delivery(&s), [Delivery::Sent, Delivery::Delivered]);
    s.report(&answer, "supervisor restarted".into(), "interrupted");
    assert_eq!(delivery(&s), [Delivery::Uncertain, Delivery::Delivered]);
    assert!(!events(&s, ask(1)).iter().any(|e| matches!(
        e,
        Event::TicketFinished { .. } | Event::ReportArrived { .. }
    )));

    assert_eq!(s.post(ask(1), Author::Sous, "on it").unwrap(), None);
    assert!(!s.ask_view(ask(1)).unwrap().owed);
}

#[test]
fn ticket_events_are_recorded_once_and_relinks_show_in_both_threads() {
    let mut s = on();
    s.create_ask("ship", None, None, Source::HeadChef).unwrap();
    s.create_ask("split off", None, None, Source::HeadChef)
        .unwrap();
    let id = s.queue_ticket(Ticket {
        cook: "eng".into(),
        text: "work".into(),
        ask: Some(ask(1)),
        ..Ticket::default()
    });
    s.ticket_started(&id);
    s.ticket_started(&id);
    s.report(&id, "done".into(), "completed");
    s.report(&id, "replayed".into(), "completed");
    let t = &s.tickets[0];
    assert!(t.queued_at.is_some() && t.started_at.is_some() && t.finished_at.is_some());
    assert!(s.reports[0].received_at.is_some());
    let report = s.reports[0].id.clone();
    assert_eq!(
        events(&s, ask(1))[1..],
        [
            Event::TicketQueued {
                ticket: id.clone(),
                cook: "eng".into()
            },
            Event::TicketStarted {
                ticket: id.clone(),
                cook: "eng".into()
            },
            Event::TicketFinished {
                ticket: id.clone(),
                cook: "eng".into(),
                outcome: "completed".into(),
            },
            Event::ReportArrived {
                ticket: id.clone(),
                cook: "eng".into(),
                report,
                interim: false,
            },
        ]
    );

    s.relink_ticket(&id, ask(2)).unwrap();
    s.relink_ticket(&id, ask(2)).unwrap();
    let relinked = Event::TicketRelinked {
        ticket: id.clone(),
        from: Some(ask(1)),
        to: ask(2),
    };
    assert_eq!(events(&s, ask(1)).last(), Some(&relinked));
    assert_eq!(events(&s, ask(2))[1..], [relinked]);
    assert_eq!(s.ask_view(ask(2)).unwrap().tickets, [id.as_str()]);
    assert!(s.relink_ticket("nope", ask(2)).is_err());
}

#[test]
fn with_the_board_off_tickets_and_reports_carry_nothing_new() {
    let mut s = State::default();
    let id = s.queue_ticket(Ticket {
        cook: "eng".into(),
        text: "work".into(),
        ..Ticket::default()
    });
    s.ticket_started(&id);
    s.report(&id, "done".into(), "completed");
    let saved = serde_json::to_value(&s).unwrap();
    assert_eq!(
        saved["tickets"][0]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        [
            "cook",
            "id",
            "origin",
            "queued_at",
            "reply_to",
            "status",
            "text"
        ]
    );
    assert!(saved["reports"][0].get("created_at").is_none());
    assert!(saved.get("board").is_none() && saved.get("receipts").is_none());
}

#[test]
fn peer_tickets_remember_their_ask_for_the_reply() {
    let mut s = on();
    s.create_ask("ask the other kitchen", None, None, Source::HeadChef)
        .unwrap();
    s.create_ask("another", None, None, Source::HeadChef)
        .unwrap();
    let (other, third) = (Path::new("/k/other"), Path::new("/k/third"));
    s.sent_peer_ticket(ask(1), "abcd1234", "other", other)
        .unwrap();
    s.sent_peer_ticket(ask(1), "abcd1234", "other", other)
        .unwrap();
    let error = s
        .sent_peer_ticket(ask(2), "abcd1234", "other", other)
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        "Refused: ticket abcd1234 to other is already linked to ask A1 on your board. Use that ask ID to retry the original send."
    );
    assert_eq!(s.reply_ask("abcd1234", other), Some(ask(1)));
    // The same ticket ID from a kitchen this one never sent it to is not its reply.
    assert_eq!(s.reply_ask("abcd1234", third), None);
    assert_eq!(s.reply_ask("ffff0000", other), None);
    assert_eq!(events(&s, ask(1)).len(), 2);

    // A record saved before receivers were kept matches by ticket ID alone.
    s.board.outgoing[0].instance = None;
    assert_eq!(s.reply_ask("abcd1234", third), Some(ask(1)));
}

#[test]
fn the_sous_accepting_a_peer_ticket_finishes_it_without_a_report() {
    let mut s = on();
    s.create_ask("from a peer", None, None, Source::Kitchen("other".into()))
        .unwrap();
    s.agents.insert(
        "sous".into(),
        serde_json::from_value(serde_json::json!({
            "name": "sous", "role": "sous", "cwd": "/w", "execution": "e",
            "handle": "Starting", "socket": null, "ready": true, "busy": true,
            "prompt": null, "active": null
        }))
        .unwrap(),
    );
    let id = s.queue_ticket(Ticket {
        cook: "sous".into(),
        text: "work".into(),
        ask: Some(ask(1)),
        ..Ticket::default()
    });
    s.agents.get_mut("sous").unwrap().active = Some(id.clone());
    s.accept_ticket("sous", Some("p1".into()));
    assert_eq!(s.tickets[0].status, "completed");
    assert!(s.reports.is_empty());
    assert_eq!(
        events(&s, ask(1)).last(),
        Some(&Event::TicketFinished {
            ticket: id,
            cook: "sous".into(),
            outcome: "completed".into(),
        })
    );
}

#[test]
fn an_agent_not_yet_checked_shows_unknown_liveness() {
    let mut s = on();
    s.agents.insert(
        "eng".into(),
        serde_json::from_value(serde_json::json!({
            "name": "eng", "role": "eng", "cwd": "/w", "execution": "e",
            "handle": {"Hosted": "1"}, "socket": null, "ready": true, "busy": false,
            "prompt": null, "active": null
        }))
        .unwrap(),
    );
    let state = |liveness: &BTreeMap<String, bool>| {
        let view = serde_json::to_value(s.snapshot(1, liveness).unwrap()).unwrap();
        (
            view["agents"][0]["state"].clone(),
            view["agents"][0]["alive"].clone(),
        )
    };
    let mut liveness = BTreeMap::new();
    assert_eq!(
        state(&liveness),
        (serde_json::json!("unknown"), serde_json::Value::Null)
    );
    liveness.insert("eng".into(), false);
    assert_eq!(
        state(&liveness),
        (serde_json::json!("exited"), serde_json::json!(false))
    );
    liveness.insert("eng".into(), true);
    assert_eq!(
        state(&liveness),
        (serde_json::json!("idle"), serde_json::json!(true))
    );
}

#[test]
fn an_explainer_is_attached_refreshed_and_detached_and_a_refresh_asks_the_sous() {
    let mut s = on();
    s.create_ask("ship", None, None, Source::HeadChef).unwrap();
    let error = s.refresh_explainer(ask(1)).unwrap_err().to_string();
    assert!(error.contains("no explainer to refresh"), "{error}");
    let page = tempfile::Builder::new().suffix(".html").tempfile().unwrap();
    let path = page.path().display().to_string();
    let text = tempfile::NamedTempFile::new().unwrap();
    let text = text.path().display().to_string();
    let attach = |link: Option<&str>| AskChanges {
        explainer: Some(link.map(String::from)),
        ..Default::default()
    };
    for bad in [
        "relative.html",
        "/no/such/page.html",
        "ftp://x/y",
        text.as_str(),
    ] {
        let error = s
            .update_ask(ask(1), &attach(Some(bad)))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("Refused: pass an existing HTML file or a full https:// or http:// URL"),
            "{error}"
        );
    }
    s.update_ask(ask(1), &attach(Some(&path))).unwrap();
    let first = s.board.ask(ask(1)).unwrap().explainer.clone().unwrap();
    assert_eq!(first.link, path);
    // Attaching the same page again is a refresh, recorded as one.
    s.update_ask(ask(1), &attach(Some(&path))).unwrap();
    let url = "https://example.com/explainer.html";
    s.update_ask(ask(1), &attach(Some(url))).unwrap();
    assert_eq!(
        s.board
            .ask(ask(1))
            .unwrap()
            .explainer
            .as_ref()
            .unwrap()
            .link,
        url
    );

    let ticket = s.refresh_explainer(ask(1)).unwrap();
    let message = s.tickets.iter().find(|t| t.id == ticket).unwrap();
    assert!(message.head_chef && message.cook == "sous" && message.ask == Some(ask(1)));
    assert!(message.text.contains(url) && message.text.contains("refresh the explainer"));

    s.update_ask(ask(1), &attach(None)).unwrap();
    s.update_ask(ask(1), &attach(None)).unwrap();
    assert!(s.board.ask(ask(1)).unwrap().explainer.is_none());
    let set: Vec<_> = events(&s, ask(1))
        .into_iter()
        .filter_map(|e| match e {
            Event::ExplainerSet { link } => Some(link),
            _ => None,
        })
        .collect();
    assert_eq!(
        set,
        [Some(path.clone()), Some(path), Some(url.into()), None],
        "detaching twice records once"
    );
}

#[test]
fn an_explainer_url_needs_a_host_and_a_refused_one_keeps_the_working_link() {
    let mut s = on();
    s.create_ask("ship", None, None, Source::HeadChef).unwrap();
    let attach = |s: &mut State, link: &str| {
        s.update_ask(
            ask(1),
            &AskChanges {
                explainer: Some(Some(link.into())),
                ..Default::default()
            },
        )
    };
    for good in [
        "https://example.com",
        "http://localhost:8000/board.html",
        "https://[::1]:8080/page",
        "https://user@host.example/x?y=1#top",
    ] {
        attach(&mut s, good).unwrap_or_else(|e| panic!("{good}: {e}"));
    }
    let working = "https://example.com/explainer.html";
    attach(&mut s, working).unwrap();
    for bad in [
        "https://",
        "http://",
        "https:///page.html",
        "https://?q",
        "https://user@/x",
        "https://:8080/x",
        "https://[]/x",
        "https://exa mple.com/x",
        "https://example.com/a page.html",
    ] {
        let error = attach(&mut s, bad).unwrap_err().to_string();
        assert!(
            error.contains("Refused: pass an existing HTML file or a full https:// or http:// URL"),
            "{bad}: {error}"
        );
    }
    assert_eq!(
        s.board
            .ask(ask(1))
            .unwrap()
            .explainer
            .as_ref()
            .unwrap()
            .link,
        working
    );
}

#[test]
fn an_interim_report_shows_in_its_asks_thread_once() {
    let mut s = on();
    s.create_ask("ship", None, None, Source::HeadChef).unwrap();
    let id = s.queue_ticket(Ticket {
        cook: "eng".into(),
        text: "work".into(),
        ask: Some(ask(1)),
        ..Ticket::default()
    });
    s.agents.insert(
        "eng".into(),
        serde_json::from_value(serde_json::json!({
            "name": "eng", "role": "eng", "cwd": "/w", "execution": "e",
            "handle": {"Hosted": "1"}, "socket": null, "ready": true, "busy": true,
            "prompt": "p1", "active": id
        }))
        .unwrap(),
    );
    for _ in 0..2 {
        s.untracked("eng", "attention:1".into(), "blocked".into(), "blocked");
    }
    let report = s.reports[0].id.clone();
    let arrived: Vec<_> = events(&s, ask(1))
        .into_iter()
        .filter(|e| matches!(e, Event::ReportArrived { .. }))
        .collect();
    assert_eq!(
        arrived,
        [Event::ReportArrived {
            ticket: id,
            cook: "eng".into(),
            report,
            interim: true,
        }]
    );
}
