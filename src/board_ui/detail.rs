//! Everything about one item, wrapped to a width and never cut short: a question with every
//! option, a ticket with its whole text and latest report, an ask with its questions, tickets
//! and newest thread entries. The tree shows it beside itself on a wide screen.

use super::{
    Context,
    digest::{owed_text, wrap},
    model::{Item, age, first_line},
    widgets::{self, BOLD, DIM, SOUS, YOU},
};
use crate::board::{AskState, Author, Event, QuestionState, Source};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

/// How many of an ask's newest thread entries its detail shows.
const RECENT: usize = 5;
/// Stands in for a report the board is still fetching.
pub const FETCHING: &str = "Fetching the report…";

/// Paragraphs of one style each; a paragraph's own newlines start new lines.
#[derive(Default)]
struct Detail(Vec<(Style, String)>);
impl Detail {
    fn add(&mut self, style: Style, text: impl Into<String>) {
        self.0.push((style, text.into()));
    }
    fn gap(&mut self) {
        self.add(Style::new(), "");
    }
}

/// `item`'s detail as lines wrapped to `width`.
pub fn lines(cx: &Context, item: &Item, width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for (style, text) in detail(cx, item).0 {
        for line in text.split('\n') {
            let indent = line.len() - line.trim_start().len();
            for row in wrap(line, width, indent, indent) {
                out.push(Line::from(Span::styled(
                    format!("{}{row}", " ".repeat(indent)),
                    style,
                )));
            }
        }
    }
    out
}

/// The ticket whose report `item`'s detail shows, and that report's ID, when the snapshot
/// lacks its text and it has not been fetched yet.
pub fn report_to_fetch(cx: &Context, item: &Item) -> Option<(String, String)> {
    let model = cx.model;
    let ticket = match item {
        Item::Ticket(id) => id.as_str(),
        Item::Cook(name) => model.agent(name)?.active.as_deref()?,
        _ => return None,
    };
    let report = model.latest_report(ticket)?;
    let known = model.unread_report(report).is_some() || cx.fetched.contains_key(report);
    (!known).then(|| (ticket.to_owned(), report.to_owned()))
}

fn detail(cx: &Context, item: &Item) -> Detail {
    let model = cx.model;
    let mut d = Detail::default();
    if let Item::Ask(id) = item {
        ask(cx, *id, &mut d);
        return d;
    }
    item_detail(cx, item, &mut d);
    // Then the ask it serves, so the pane also says what the work is for.
    d.gap();
    match model.ask_of(item) {
        Some(id) => {
            d.add(DIM, "── Ask");
            ask(cx, id, &mut d);
        }
        None => d.add(DIM, "── Not linked to an ask"),
    }
    d
}

fn item_detail(cx: &Context, item: &Item, d: &mut Detail) {
    let model = cx.model;
    match item {
        Item::Ask(_) => {}
        Item::Question(id) => {
            let Some(q) = model.question(*id) else {
                return;
            };
            let (first, rest) = q.text.split_once('\n').unwrap_or((&q.text, ""));
            d.add(BOLD, format!("{} {first}", q.id));
            if !rest.trim().is_empty() {
                d.add(Style::new(), rest.trim());
            }
            for (n, option) in q.options.iter().enumerate() {
                d.gap();
                if n + 1 == q.recommend {
                    d.add(YOU, format!("{}. {} (recommended)", n + 1, option.label));
                } else {
                    d.add(BOLD, format!("{}. {}", n + 1, option.label));
                }
                d.add(Style::new(), format!("   {}", option.reason));
            }
            match (&q.state, &q.answer) {
                (QuestionState::Answered, Some(answer)) => {
                    d.gap();
                    d.add(DIM, format!("Answered: {}", answer.text));
                }
                (QuestionState::Withdrawn, _) => {
                    d.gap();
                    let reason = q.reason.as_deref().map(|r| format!(": {r}"));
                    d.add(DIM, format!("Withdrawn{}", reason.unwrap_or_default()));
                }
                _ => {}
            }
        }
        Item::Ticket(id) => ticket(cx, id, None, d),
        Item::Report(id) => match model.report(id).and_then(|r| r.ticket.clone()) {
            Some(t) => ticket(cx, &t, Some(id), d),
            None => {
                let text = model.report(id).map(|r| r.text.clone()).unwrap_or_default();
                d.add(BOLD, "Report");
                d.add(Style::new(), text);
            }
        },
        Item::Cook(name) => {
            let agent = model.agent(name);
            d.add(SOUS, format!("{name} is blocked"));
            d.add(
                Style::new(),
                agent.and_then(|a| a.blocked.clone()).unwrap_or_default(),
            );
            if let Some(t) = agent.and_then(|a| a.active.clone()) {
                d.gap();
                ticket(cx, &t, None, d);
            }
        }
        Item::Entry(index) => {
            let Some(row) = model.entries.get(*index) else {
                return;
            };
            if let Some(owed) = model.owed.iter().find(|o| o.item == *item) {
                d.add(SOUS, owed_text(model, owed, cx.now));
                d.gap();
            }
            match &row.entry.event {
                Event::Message { from, text, .. } => {
                    let who = match from {
                        Author::HeadChef => "You wrote",
                        Author::Sous => "The sous wrote",
                    };
                    let when = match age(cx.now, row.entry.at).as_str() {
                        "now" => "just now".to_owned(),
                        old => format!("{old} ago"),
                    };
                    d.add(BOLD, format!("{who} {when}"));
                    d.add(Style::new(), text.clone());
                }
                _ => d.add(Style::new(), widgets::entry_text(model, row)),
            }
        }
    }
}

fn ticket(cx: &Context, id: &str, report: Option<&str>, d: &mut Detail) {
    let model = cx.model;
    let Some(t) = model.ticket(id) else {
        d.add(DIM, format!("Ticket {id} is no longer in the kitchen"));
        return;
    };
    let state = widgets::ticket_state(model, t, cx.now);
    d.add(
        state.style,
        format!(
            "{} · {} · {}",
            t.cook,
            state.content,
            crate::state::short(&t.id)
        ),
    );
    d.gap();
    d.add(Style::new(), t.text.clone());
    if let Some(reason) = model.blocked_on(&t.id) {
        d.gap();
        d.add(SOUS, format!("Blocked: {reason}"));
    }
    let latest = model.latest_report(&t.id);
    let same = |a: &str, b: &str| a.starts_with(b) || b.starts_with(a);
    let earlier = matches!((report, latest), (Some(shown), Some(latest)) if !same(shown, latest));
    let report = report.or(latest);
    // A read report's outcome is the ticket's only when it is the report that finished it.
    let finished = |id: &str| {
        let interim = model.entries.iter().any(|row| {
            matches!(&row.entry.event, Event::ReportArrived { report, interim: true, .. }
                if same(report, id))
        });
        (!interim).then(|| t.status.clone())
    };
    let (outcome, text) = match report {
        Some(id) => match (model.unread_report(id), cx.fetched.get(id)) {
            (Some(r), _) => (Some(r.outcome.clone()), r.text.clone()),
            (None, Some(text)) => (finished(id), text.clone()),
            (None, None) => match cx.fetch_error {
                Some((failed, error)) if failed == id => {
                    (finished(id), format!("Couldn't fetch the report: {error}"))
                }
                _ => (finished(id), FETCHING.to_owned()),
            },
        },
        None => match model.report_for(&t.id) {
            Some(r) => (Some(r.outcome.clone()), r.text.clone()),
            None => return,
        },
    };
    let label = if earlier {
        "Earlier report"
    } else {
        "Latest report"
    };
    d.gap();
    d.add(
        BOLD,
        match outcome {
            Some(outcome) => format!("{label} ({outcome})"),
            None => label.to_owned(),
        },
    );
    d.add(Style::new(), text);
}

fn ask(cx: &Context, id: crate::board::AskId, d: &mut Detail) {
    let model = cx.model;
    let Some(a) = model.ask(id) else {
        return;
    };
    d.add(BOLD, format!("{id} {}", a.ask.title));
    let mut about = vec![
        match a.ask.state {
            AskState::Open => "open",
            AskState::Done => "done",
            AskState::Dropped => "dropped",
        }
        .to_owned(),
    ];
    if let Source::Kitchen(kitchen) = &a.ask.source {
        about.push(format!("from {kitchen}"));
    }
    about.extend(widgets::explainer_age(cx, id));
    d.add(DIM, about.join(" · "));

    let questions: Vec<_> = model.questions.iter().filter(|q| q.ask == id).collect();
    if !questions.is_empty() {
        d.gap();
        d.add(BOLD, "Questions");
        for q in questions {
            let (style, state) = match q.state {
                QuestionState::Open => (YOU, "open"),
                QuestionState::Answered => (DIM, "answered"),
                QuestionState::Withdrawn => (DIM, "withdrawn"),
            };
            d.add(
                style,
                format!("  {} {} ({state})", q.id, first_line(&q.text)),
            );
        }
    }
    if !a.tickets.is_empty() {
        d.gap();
        d.add(BOLD, "Tickets");
        for t in a.tickets.iter().filter_map(|t| model.ticket(t)) {
            let state = widgets::ticket_state(model, t, cx.now);
            d.add(
                state.style,
                format!("  {} · {} · {}", t.cook, state.content, first_line(&t.text)),
            );
        }
    }
    let thread: Vec<_> = model.thread(id).collect();
    d.gap();
    d.add(BOLD, "Latest in the thread");
    if thread.is_empty() {
        d.add(DIM, "  nothing yet");
    }
    for (_, row) in thread.iter().skip(thread.len().saturating_sub(RECENT)) {
        let when = format!("  {:>4} ", age(cx.now, row.entry.at));
        match &row.entry.event {
            Event::Message { from, text, .. } => {
                let (who, style) = match from {
                    Author::HeadChef => ("You", Style::new()),
                    Author::Sous => ("Sous", SOUS),
                };
                d.add(style, format!("{when}{who}: {}", text.trim()));
            }
            _ => d.add(DIM, format!("{when}{}", widgets::entry_text(model, row))),
        }
    }
}

/// Draws `lines` into `area` from line `scroll`, a `↓` marking more below, and returns the
/// scroll it drew at: never past the point where the last line is in view.
pub fn draw(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    lines: Vec<Line<'static>>,
    scroll: usize,
) -> usize {
    let height = usize::from(area.height);
    let scroll = scroll.min(lines.len().saturating_sub(height));
    let more = lines.len() > scroll + height;
    let shown: Vec<_> = lines.into_iter().skip(scroll).take(height).collect();
    frame.render_widget(ratatui::widgets::Paragraph::new(shown), area);
    if more && area.width > 0 && area.height > 0 {
        frame
            .buffer_mut()
            .set_string(area.right() - 1, area.bottom() - 1, "↓", DIM);
    }
    scroll
}

/// `lines` wrapped to `width`, each keeping its first span's style.
pub fn wrapped(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .flat_map(|line| {
            let style = line.spans.first().map_or(line.style, |s| s.style);
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            wrap(&text, width, 0, 0)
                .into_iter()
                .map(move |row| Line::from(Span::styled(row, style)))
        })
        .collect()
}
