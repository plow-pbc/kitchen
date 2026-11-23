//! Tree: the ranked ask tree with questions inline under the ask they block, and everything
//! about the selected row beside it when wide. Enter on an ask, or on work linked to one, opens
//! the ask's thread; `o` opens a row's full text.
//!
//! Under each open ask sit, in order: its open questions, what the sous owes on it, its cooks'
//! working, queued and unread tickets, its open child asks, and one folded `done (N)` row
//! holding its done and dropped child asks and its finished tickets, newest first. A closed
//! ask's own finished tickets and closed children sit right under it. Among siblings an ask
//! with an open question anywhere below it floats up; rank order holds otherwise. Live work
//! whose ask is not in the tree (unlinked, or under a closed ask) gathers in one group, each
//! row tagged with its ask, and a last `done (N)` row holds the closed top-level asks and the
//! finished unlinked tickets.
//!
//! The rows are rebuilt from the model on every draw and key. The tree keeps only what the
//! head chef chose: the selected row, which rows he folded or unfolded, and the scroll offset.

use crate::board::{AskId, AskState, Source};
use crate::board_ui::{
    Action, Context, detail,
    digest::owed_text,
    model::{Item, Model, Owed, age, first_line},
    widgets::{self, BOLD, DIM, DONE, SOUS, WORKING, YOU, ask_tag},
};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Constraint, Layout as Split, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use std::collections::{HashMap, HashSet};

/// How many of an ask's finished tickets an unfolded Done row shows, newest first.
const DONE_SHOWN: usize = 8;
/// The deepest a row is indented; deeper rows line up with it so titles keep their room.
const MAX_INDENT: usize = 5;
/// The fewest tree rows a short terminal keeps before the footer and spacer give way.
const MIN_TREE: u16 = 8;
/// The fewest tree rows worth giving a row to the status line.
const STATUS_TREE: u16 = 3;
/// From this width the selected ask's thread sits beside the tree.
const WIDE: u16 = 100;
/// The footer's height under the tree when narrow, its rule included.
const FOOTER: u16 = 5;
/// The widest a ticket's summary gets in a card.
const SUMMARY: usize = 100;

/// What the tree made of a jump to an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selected {
    /// The tree has no row for the item.
    No,
    /// Its row is selected.
    Row,
    /// Its row is selected and everything about it shows beside the tree.
    WithDetail,
}

#[derive(Default)]
pub struct Tree {
    selected: Option<Node>,
    /// The selected row's position, for when its node goes away.
    index: usize,
    /// The selected row's ask, which the selection keeps to when its node goes away.
    ask: Option<AskId>,
    /// Set by the head chef's first key. Until then the selection rests on the first open
    /// question, so one arriving after the board opened is where he lands.
    driven: bool,
    /// Rows the head chef folded (false) or unfolded (true); the rest keep their default.
    folds: Vec<(Node, bool)>,
    /// The first tree line shown.
    scroll: usize,
    /// The row the detail pane showed last frame, and how far the pane is scrolled.
    shown: Option<Node>,
    detail_scroll: usize,
    /// The last frame had room for the detail pane.
    wide: bool,
}

/// One selectable row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Item(Item),
    /// The folded done and dropped child asks and finished tickets of an open ask, or of the
    /// top level.
    Done(Option<AskId>),
    /// The group of work whose ask is not in the tree.
    Other,
    /// The older finished tickets a done row holds but does not list.
    More(Option<AskId>),
}

struct Row {
    node: Node,
    depth: usize,
    /// Away from its ask, so the row names it.
    tagged: bool,
}

/// The tree's shape for one model, worked out once per draw or key: which asks it shows,
/// their sorted children, what sits under each, and what each subtree holds.
struct Shape<'m> {
    model: &'m Model,
    shown: HashSet<AskId>,
    /// Children by parent, `None` for the roots, in display order.
    kids: HashMap<Option<AskId>, Vec<AskId>>,
    /// What sits under each ask, `None` for the bottom group.
    work: HashMap<Option<AskId>, Work>,
    /// Asks with an open question on them or below them.
    needs_you: HashSet<AskId>,
    /// Asks with something the sous owes on them or below them.
    owes: HashSet<AskId>,
    /// Asks with something still going on them or below them: an open ask, or live work.
    live: HashSet<AskId>,
    /// Done and dropped asks by parent (`None` at the top level), newest first.
    closed: HashMap<Option<AskId>, Vec<AskId>>,
    /// Finished, read tickets by ask (`None` for unlinked), newest first.
    finished: HashMap<Option<AskId>, Vec<String>>,
}

/// What sits under one ask besides its child asks.
#[derive(Default)]
struct Work {
    /// Open questions, then what the sous owes, then working, queued and unread tickets.
    live: Vec<Node>,
}

impl<'m> Shape<'m> {
    fn new(model: &'m Model) -> Shape<'m> {
        let open = || model.asks.iter().filter(|a| a.ask.state == AskState::Open);
        let shown: HashSet<AskId> = open().map(|a| a.ask.id).collect();
        let mut kids: HashMap<Option<AskId>, Vec<AskId>> = HashMap::new();
        // An open ask under a closed one has nowhere to hang, so it becomes a root.
        for a in open() {
            let parent = a.ask.parent.filter(|p| shown.contains(p));
            kids.entry(parent).or_default().push(a.ask.id);
        }
        let mut closed_asks: Vec<_> = model
            .asks
            .iter()
            .filter(|a| a.ask.state != AskState::Open)
            .collect();
        closed_asks.sort_by_key(|a| std::cmp::Reverse(a.ask.updated_at));
        let mut closed: HashMap<Option<AskId>, Vec<AskId>> = HashMap::new();
        for a in closed_asks {
            let parent = a.ask.parent.filter(|p| model.ask(*p).is_some());
            closed.entry(parent).or_default().push(a.ask.id);
        }
        let mut shape = Shape {
            model,
            shown,
            kids,
            work: HashMap::new(),
            needs_you: HashSet::new(),
            owes: HashSet::new(),
            live: HashSet::new(),
            closed,
            finished: HashMap::new(),
        };
        shape.index_work();
        let roots = shape.children(None).to_vec();
        for root in roots {
            shape.mark(root);
        }
        for siblings in shape.kids.values_mut() {
            siblings.sort_by_key(|a| !shape.needs_you.contains(a));
        }
        shape
    }

    /// Files every question, debt and ticket under the ask it sits under.
    fn index_work(&mut self) {
        let model = self.model;
        for q in model.waiting.iter().filter_map(|q| model.question(*q)) {
            self.work_of(Some(q.ask))
                .live
                .push(Node::Item(Item::Question(q.id)));
        }
        for owed in model.owed.iter().filter(|o| !shown_on_ticket(model, o)) {
            self.work_of(owed.ask)
                .live
                .push(Node::Item(owed.item.clone()));
        }
        let ask_of = |id: &str| model.ticket(id).and_then(|t| t.ask);
        for id in model.working.iter().chain(&model.queued) {
            self.work_of(ask_of(id))
                .live
                .push(Node::Item(Item::Ticket(id.clone())));
        }
        for id in &model.done {
            if model.report_for(id).is_some() {
                self.work_of(ask_of(id))
                    .live
                    .push(Node::Item(Item::Ticket(id.clone())));
            } else {
                let ask = ask_of(id).filter(|a| model.ask(*a).is_some());
                self.finished.entry(ask).or_default().push(id.clone());
            }
        }
    }

    fn is_closed(&self, ask: AskId) -> bool {
        !self.shown.contains(&ask) && self.model.ask(ask).is_some()
    }

    /// What a `done (N)` row, or a closed ask, holds: closed child asks, then finished tickets.
    fn done_of(&self, ask: Option<AskId>) -> (&[AskId], &[String]) {
        (
            self.closed.get(&ask).map_or(&[], Vec::as_slice),
            self.finished.get(&ask).map_or(&[], Vec::as_slice),
        )
    }

    fn done_count(&self, ask: Option<AskId>) -> usize {
        let (asks, tickets) = self.done_of(ask);
        asks.len() + tickets.len()
    }

    fn work_of(&mut self, ask: Option<AskId>) -> &mut Work {
        let home = self.home(ask);
        self.work.entry(home).or_default()
    }

    /// Records what `ask`'s subtree holds; returns (needs you, owes, live) for its parent.
    fn mark(&mut self, ask: AskId) -> (bool, bool, bool) {
        let row = self.model.ask(ask);
        let model = self.model;
        let mut needs = row.is_some_and(|r| r.waiting);
        let mut owes = model.owed.iter().any(|o| self.home(o.ask) == Some(ask));
        let mut live = row.is_some_and(|r| r.ask.state == AskState::Open)
            || self
                .work
                .get(&Some(ask))
                .is_some_and(|w| !w.live.is_empty());
        for child in self.children(Some(ask)).to_vec() {
            let (n, o, l) = self.mark(child);
            needs |= n;
            owes |= o;
            live |= l;
        }
        for (set, on) in [
            (&mut self.needs_you, needs),
            (&mut self.owes, owes),
            (&mut self.live, live),
        ] {
            if on {
                set.insert(ask);
            }
        }
        (needs, owes, live)
    }

    fn children(&self, ask: Option<AskId>) -> &[AskId] {
        self.kids.get(&ask).map_or(&[], Vec::as_slice)
    }

    fn work(&self, home: Option<AskId>) -> Option<&Work> {
        self.work.get(&home)
    }

    /// Where an item with this ask sits: under the ask, or in the bottom group (`None`).
    fn home(&self, ask: Option<AskId>) -> Option<AskId> {
        ask.filter(|a| self.shown.contains(a))
    }

    /// Nothing to fold under the ask: no child asks, questions or work.
    fn is_empty(&self, ask: AskId) -> bool {
        self.children(Some(ask)).is_empty()
            && self.work(Some(ask)).is_none()
            && self.done_count(Some(ask)) == 0
    }
}

fn push_live(work: &Work, depth: usize, rows: &mut Vec<Row>) {
    rows.extend(work.live.iter().map(|node| Row {
        node: node.clone(),
        depth,
        tagged: false,
    }));
}

/// Whether an owed item shows as its ticket's state rather than as a row of its own: a blocked
/// cook on its working ticket, an unread report on its finished one.
fn shown_on_ticket(model: &Model, owed: &Owed) -> bool {
    match &owed.item {
        Item::Cook(name) => model
            .agent(name)
            .and_then(|a| a.active.as_ref())
            .is_some_and(|t| model.working.contains(t)),
        Item::Report(id) => model
            .report(id)
            .and_then(|r| r.ticket.as_deref())
            .is_some_and(|t| model.done.iter().any(|d| crate::state::short(d) == t)),
        _ => false,
    }
}

impl Tree {
    fn open(&self, shape: &Shape, node: &Node) -> bool {
        if let Some((_, open)) = self.folds.iter().find(|(n, _)| n == node) {
            return *open;
        }
        match node {
            Node::Item(Item::Ask(id)) => shape.live.contains(id),
            Node::Done(_) => false,
            _ => true,
        }
    }

    fn set_open(&mut self, node: Node, open: bool) {
        self.folds.retain(|(n, _)| *n != node);
        self.folds.push((node, open));
    }

    fn toggle(&mut self, shape: &Shape, node: Node) {
        let open = self.open(shape, &node);
        self.set_open(node, !open);
    }

    /// The rows, with the selected row's ask unfolded into view when its node has gone and
    /// the ask itself is folded away, so the selection never moves to another ask.
    fn kept_rows(&mut self, shape: &Shape) -> Vec<Row> {
        let rows = self.rows(shape);
        let Some(ask) = self.ask.filter(|a| shape.model.ask(*a).is_some()) else {
            return rows;
        };
        let gone = self
            .selected
            .as_ref()
            .is_some_and(|node| !rows.iter().any(|r| &r.node == node));
        let hidden = !rows.iter().any(|r| r.node == Node::Item(Item::Ask(ask)));
        if !(gone && hidden) {
            return rows;
        }
        self.unfold_to(shape, ask);
        self.rows(shape)
    }

    /// Opens what hides `ask`'s row: its parents, and the `done (N)` row that holds a closed
    /// ask under an open parent or at the top.
    fn unfold_to(&mut self, shape: &Shape, ask: AskId) {
        let mut at = ask;
        loop {
            let closed = shape.is_closed(at);
            let parent = shape
                .model
                .ask(at)
                .and_then(|a| a.ask.parent)
                .filter(|p| shape.model.ask(*p).is_some());
            let Some(parent) = parent else {
                if closed {
                    self.set_open(Node::Done(None), true);
                }
                return;
            };
            match (closed, shape.is_closed(parent)) {
                // An open ask under a closed one is a root.
                (false, true) => return,
                (true, false) => self.set_open(Node::Done(Some(parent)), true),
                _ => {}
            }
            self.set_open(Node::Item(Item::Ask(parent)), true);
            at = parent;
        }
    }

    /// Opens what hides a finished ticket of `ask`.
    fn unfold_to_finished(&mut self, shape: &Shape, ask: Option<AskId>) {
        match ask {
            Some(ask) => {
                self.unfold_to(shape, ask);
                self.set_open(Node::Item(Item::Ask(ask)), true);
                if !shape.is_closed(ask) {
                    self.set_open(Node::Done(Some(ask)), true);
                }
            }
            None => self.set_open(Node::Done(None), true),
        }
    }

    fn rows(&self, shape: &Shape) -> Vec<Row> {
        let mut rows = Vec::new();
        for ask in shape.children(None) {
            self.push_ask(shape, *ask, 0, &mut rows);
        }
        if let Some(work) = shape.work(None) {
            rows.push(Row {
                node: Node::Other,
                depth: 0,
                tagged: false,
            });
            if self.open(shape, &Node::Other) {
                push_live(work, 1, &mut rows);
            }
        }
        self.push_done(shape, None, 0, &mut rows);
        rows
    }

    fn push_ask(&self, shape: &Shape, ask: AskId, depth: usize, rows: &mut Vec<Row>) {
        let node = Node::Item(Item::Ask(ask));
        let open = self.open(shape, &node);
        rows.push(Row {
            node,
            depth,
            tagged: false,
        });
        if !open {
            return;
        }
        if let Some(work) = shape.work(Some(ask)) {
            push_live(work, depth + 1, rows);
        }
        for child in shape.children(Some(ask)) {
            self.push_ask(shape, *child, depth + 1, rows);
        }
        self.push_done(shape, Some(ask), depth + 1, rows);
    }

    /// A `done (N)` row and, unfolded, what it holds.
    fn push_done(&self, shape: &Shape, ask: Option<AskId>, depth: usize, rows: &mut Vec<Row>) {
        if shape.done_count(ask) == 0 {
            return;
        }
        let node = Node::Done(ask);
        let open = self.open(shape, &node);
        rows.push(Row {
            node,
            depth,
            tagged: false,
        });
        if open {
            self.push_finished(shape, ask, depth + 1, rows);
        }
    }

    /// Closed child asks, each with what it holds when unfolded, then finished tickets.
    fn push_finished(&self, shape: &Shape, ask: Option<AskId>, depth: usize, rows: &mut Vec<Row>) {
        let (asks, tickets) = shape.done_of(ask);
        for closed in asks {
            let node = Node::Item(Item::Ask(*closed));
            let open = self.open(shape, &node);
            rows.push(Row {
                node,
                depth,
                tagged: false,
            });
            if open {
                self.push_finished(shape, Some(*closed), depth + 1, rows);
            }
        }
        rows.extend(tickets.iter().take(DONE_SHOWN).map(|t| Row {
            node: Node::Item(Item::Ticket(t.clone())),
            depth,
            tagged: ask.is_none(),
        }));
        if tickets.len() > DONE_SHOWN {
            rows.push(Row {
                node: Node::More(ask),
                depth,
                tagged: false,
            });
        }
    }

    /// The selected row after a snapshot may have moved or removed it: the same node, else its
    /// ask's row, else the row where it was.
    fn resolve(&mut self, rows: &[Row], model: &Model) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let question = rows
            .iter()
            .position(|r| matches!(r.node, Node::Item(Item::Question(_))));
        if let Some(question) = question.filter(|_| !self.driven) {
            self.select(rows, question);
        }
        let ask_row = || {
            let ask = Node::Item(Item::Ask(self.ask?));
            rows.iter().position(|r| r.node == ask)
        };
        let index = self
            .selected
            .as_ref()
            .and_then(|node| rows.iter().position(|r| &r.node == node))
            .or_else(ask_row)
            .unwrap_or(self.index.min(rows.len() - 1));
        self.select(rows, index);
        self.ask = ask_of(model, &rows[index].node);
        Some(index)
    }

    fn select(&mut self, rows: &[Row], index: usize) {
        self.index = index;
        self.selected = rows.get(index).map(|r| r.node.clone());
    }

    /// The row of the next open question after the selected one, wrapping round.
    fn next_question(rows: &[Row], from: usize) -> Option<usize> {
        (1..=rows.len())
            .map(|step| (from + step) % rows.len())
            .find(|i| matches!(rows[*i].node, Node::Item(Item::Question(_))))
    }

    /// The row of the nearest row above `index` that is less deep: its ask or group.
    fn parent(rows: &[Row], index: usize) -> Option<usize> {
        let depth = rows[index].depth;
        rows[..index].iter().rposition(|r| r.depth < depth)
    }
}

/// The status line: whether anything waits on the head chef, then on the sous.
fn status(model: &Model) -> Line<'static> {
    let mut spans = if model.waiting.is_empty() {
        vec![Span::styled("nothing waiting on you", DIM)]
    } else {
        vec![Span::styled("waiting on you", YOU.patch(BOLD))]
    };
    if !model.owed.is_empty() {
        spans.push(Span::styled(" · ", DIM));
        spans.push(Span::styled("waiting on the sous", SOUS));
    }
    Line::from(spans)
}

/// The line for one row, `width` columns wide.
fn line(
    shape: &Shape,
    tree: &Tree,
    row: &Row,
    now: u64,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let model = shape.model;
    let mut left = vec![Span::raw("  ".repeat(row.depth.min(MAX_INDENT)))];
    let fold = |open: bool| Span::styled(if open { "▾ " } else { "▸ " }, DIM);
    let right = match &row.node {
        Node::Item(Item::Ask(id)) => {
            let Some(a) = model.ask(*id) else {
                return Line::default();
            };
            let open = tree.open(shape, &row.node);
            if shape.is_empty(*id) {
                // A leaf ask keeps the arrow column, so asks of one depth line up.
                left.push(Span::styled("· ", DIM));
            } else {
                left.push(fold(open));
            }
            left.push(Span::styled(format!("{id} "), DIM));
            let title = if row.depth == 0 { BOLD } else { Style::new() };
            left.push(Span::styled(a.ask.title.clone(), title));
            if !open && shape.needs_you.contains(id) {
                Some(Span::styled("needs you", YOU))
            } else if !open && shape.owes.contains(id) {
                Some(Span::styled("on sous", SOUS))
            } else if a.ask.state == AskState::Done {
                Some(Span::styled("done", DONE))
            } else if a.ask.state == AskState::Dropped {
                Some(Span::styled("dropped", DIM))
            } else if let Source::Kitchen(kitchen) = &a.ask.source {
                Some(Span::styled(format!("← {kitchen}"), DIM))
            } else {
                None
            }
        }
        Node::Item(Item::Question(id)) => {
            let Some(q) = model.question(*id) else {
                return Line::default();
            };
            left.push(Span::styled("? ", YOU.patch(BOLD)));
            left.push(Span::styled(format!("{id} "), DIM));
            // The recommendation is in the card; the row keeps its width for the question.
            left.push(Span::styled(first_line(&q.text).to_owned(), YOU));
            None
        }
        Node::Item(Item::Ticket(id)) => {
            let Some(t) = model.ticket(id) else {
                return Line::default();
            };
            if row.tagged || (row.depth < 2 && shape.home(t.ask).is_none()) {
                left.push(Span::styled(format!("{} ", ask_tag(t.ask)), DIM));
            }
            left.push(Span::styled(
                format!("{} {} ", crate::state::short(id), t.cook),
                DIM,
            ));
            left.push(Span::raw(first_line(&t.text).to_owned()));
            Some(ticket_state(model, t, now))
        }
        Node::Item(item) => {
            let Some(owed) = model.owed.iter().find(|o| &o.item == item) else {
                return Line::default();
            };
            if shape.home(owed.ask).is_none() {
                left.push(Span::styled(format!("{} ", ask_tag(owed.ask)), DIM));
            }
            if let Some(id) = model.owed_id(item) {
                left.push(Span::styled(format!("{id} "), DIM));
            }
            left.push(Span::styled(owed_text(model, owed, now), SOUS));
            None
        }
        Node::Done(ask) => {
            left.push(fold(tree.open(shape, &row.node)));
            left.push(Span::styled(
                format!("done ({})", shape.done_count(*ask)),
                DIM,
            ));
            None
        }
        Node::More(ask) => {
            let listed = shape.done_of(*ask).1.len().saturating_sub(DONE_SHOWN);
            left.push(Span::styled(format!("… {listed} more"), DIM));
            None
        }
        Node::Other => {
            left.push(fold(tree.open(shape, &row.node)));
            left.push(Span::styled("Other work", BOLD));
            Some(Span::styled("unlinked or closed asks", DIM))
        }
    };
    widgets::row(selected, left, right, width)
}

/// A ticket's state as a word and its colour; a blocked cook or an unread report is the sous's.
fn ticket_state(model: &Model, t: &crate::state::Ticket, now: u64) -> Span<'static> {
    let since = |at: Option<u64>| {
        at.map(|at| format!(" {}", age(now, at)))
            .unwrap_or_default()
    };
    match t.status.as_str() {
        "queued" => Span::styled("queued", DIM),
        "delivering" | "delivered" if model.blocked_on(&t.id).is_some() => {
            Span::styled("blocked", SOUS)
        }
        "delivering" | "delivered" => {
            Span::styled(format!("working{}", since(t.started_at)), WORKING)
        }
        outcome if model.report_for(&t.id).is_some() => {
            Span::styled(format!("{outcome}, unread"), SOUS)
        }
        "completed" => Span::styled(format!("done{}", since(t.finished_at)), DONE),
        outcome => Span::styled(
            format!("{outcome}{}", since(t.finished_at)),
            widgets::outcome_style(outcome),
        ),
    }
}

/// A few lines about the selected row, for the footer or above the thread.
fn card(cx: &Context, node: &Node) -> Vec<Line<'static>> {
    let model = cx.model;
    match node {
        Node::Item(item @ Item::Ticket(id)) => {
            let mut lines = widgets::card(cx, item);
            // A ticket's first line can be a paragraph; `o` shows the whole text.
            if let Some(summary) = lines.first_mut() {
                for span in &mut summary.spans {
                    span.content = widgets::truncate(&span.content, SUMMARY).into();
                }
            }
            let owed = if let Some(reason) = model.blocked_on(id) {
                Some(format!(
                    "Blocked: {} · waiting on the sous, not you",
                    first_line(reason)
                ))
            } else {
                model
                    .report_for(id)
                    .map(|_| "Report unread · waiting on the sous, not you".to_owned())
            };
            if let Some(owed) = owed {
                lines.insert(1, Line::from(Span::styled(owed, SOUS)));
            }
            lines
        }
        Node::Item(item) => widgets::card(cx, item),
        Node::Done(ask) => vec![
            Line::from(Span::styled("Done", BOLD)),
            Line::from(Span::styled(
                match ask {
                    Some(ask) => format!("{ask}'s done and dropped asks and finished tickets"),
                    None => "Done and dropped asks, and finished unlinked tickets".into(),
                },
                DIM,
            )),
            Line::from(Span::styled("Enter or Space to show or fold them", DIM)),
        ],
        Node::More(_) => vec![
            Line::from(Span::styled("Older finished tickets", BOLD)),
            Line::from(Span::styled(
                "Not listed here; / with a ticket ID opens any of them",
                DIM,
            )),
        ],
        Node::Other => vec![
            Line::from(Span::styled("Other work", BOLD)),
            Line::from(Span::styled(
                "Live work from before the board, or under a closed ask",
                DIM,
            )),
        ],
    }
}

/// The ask a row belongs to.
fn ask_of(model: &Model, node: &Node) -> Option<AskId> {
    match node {
        Node::Item(item) => model.ask_of(item),
        Node::Done(ask) => *ask,
        Node::More(ask) => *ask,
        Node::Other => None,
    }
}

impl Tree {
    fn draw_tree(&mut self, frame: &mut Frame, area: Rect, shape: &Shape, rows: &[Row], now: u64) {
        let selected = self.resolve(rows, shape.model);
        let width = usize::from(area.width);
        let mut lines = Vec::new();
        let mut keep = 0;
        for (index, row) in rows.iter().enumerate() {
            // A blank line between top-level asks keeps the tree calm.
            if index > 0 && row.depth == 0 {
                lines.push(Line::default());
            }
            if selected == Some(index) {
                keep = lines.len();
            }
            lines.push(line(shape, self, row, now, selected == Some(index), width));
        }
        if rows.is_empty() {
            let empty = "  No asks yet. The sous records them as you ask for things.";
            lines.push(Line::from(Span::styled(
                widgets::truncate(empty, width),
                DIM,
            )));
        }
        let height = usize::from(area.height);
        if keep < self.scroll {
            self.scroll = keep;
        } else if keep >= self.scroll + height {
            self.scroll = keep + 1 - height;
        }
        self.scroll = self.scroll.min(lines.len().saturating_sub(height));
        let lines: Vec<_> = lines.into_iter().skip(self.scroll).take(height).collect();
        frame.render_widget(Paragraph::new(lines), area);
    }
}

impl Tree {
    /// Draws the main screen into `area`.
    pub fn draw(&mut self, frame: &mut Frame, area: Rect, cx: &Context) {
        let shape = Shape::new(cx.model);
        let rows = self.kept_rows(&shape);
        // On a short terminal the spacer goes first, then the footer shrinks, and with only a
        // few rows the status line goes too, so tree rows stay.
        let status_line = u16::from(area.height > STATUS_TREE);
        let spacer = u16::from(area.height > MIN_TREE + FOOTER + 1);
        let [top, _, body] = Split::vertical([
            Constraint::Length(status_line),
            Constraint::Length(spacer),
            Constraint::Fill(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(status(cx.model)), top);
        let selected = self.resolve(&rows, cx.model).map(|i| rows[i].node.clone());
        self.wide = area.width >= WIDE;
        if selected != self.shown {
            self.detail_scroll = 0;
        }
        self.shown = selected.clone();
        if self.wide {
            let left = (area.width * 11 / 20).clamp(56, 72);
            let [tree, _, rule, _, side] = Split::horizontal([
                Constraint::Length(left),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(2),
                Constraint::Fill(1),
            ])
            .areas(body);
            self.draw_tree(frame, tree, &shape, &rows, cx.now);
            let bar = vec![Line::from(Span::styled("│", DIM)); usize::from(rule.height)];
            frame.render_widget(Paragraph::new(bar), rule);
            if let Some(node) = selected {
                let width = usize::from(side.width);
                let lines = match &node {
                    Node::Item(item) => detail::lines(cx, item, width),
                    node => detail::wrapped(card(cx, node), width),
                };
                self.detail_scroll = detail::draw(frame, side, lines, self.detail_scroll);
            }
        } else {
            let footer = FOOTER.min(body.height.saturating_sub(MIN_TREE));
            // A rule and less than two lines of card is not worth a tree row.
            let footer = if footer < 3 { 0 } else { footer };
            let [tree, footer] =
                Split::vertical([Constraint::Fill(1), Constraint::Length(footer)]).areas(body);
            self.draw_tree(frame, tree, &shape, &rows, cx.now);
            if let Some(node) = selected.filter(|_| footer.height > 0) {
                frame.render_widget(
                    Paragraph::new(card(cx, &node))
                        .block(Block::default().borders(Borders::TOP).border_style(DIM))
                        .wrap(Wrap { trim: true }),
                    footer,
                );
            }
        }
    }

    /// The action for a key pressed on the main screen, or `None` to leave it to the shell.
    pub fn key(&mut self, key: KeyEvent, cx: &Context) -> Option<Action> {
        let shape = Shape::new(cx.model);
        let rows = self.kept_rows(&shape);
        // An empty board still reaches the sous.
        let Some(index) = self.resolve(&rows, cx.model) else {
            return (key.code == KeyCode::Char('s')).then_some(Action::JumpToSous(None));
        };
        self.driven = true;
        let node = rows[index].node.clone();
        let ask = ask_of(cx.model, &node);
        let foldable = match &node {
            Node::Item(item) => matches!(item, Item::Ask(_)),
            Node::More(_) => false,
            _ => true,
        };
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.select(&rows, (index + 1).min(rows.len() - 1));
            }
            KeyCode::Up | KeyCode::Char('k') => self.select(&rows, index.saturating_sub(1)),
            KeyCode::Char('g') => self.select(&rows, 0),
            KeyCode::Char('G') => self.select(&rows, rows.len() - 1),
            KeyCode::Tab => {
                if let Some(next) = Tree::next_question(&rows, index) {
                    self.select(&rows, next);
                }
            }
            KeyCode::Char(' ') if foldable => self.toggle(&shape, node),
            KeyCode::Right | KeyCode::Char('l') if foldable => self.set_open(node, true),
            KeyCode::Left | KeyCode::Char('h') => {
                if foldable && self.open(&shape, &node) {
                    self.set_open(node, false);
                } else if let Some(parent) = Tree::parent(&rows, index) {
                    self.select(&rows, parent);
                }
            }
            KeyCode::Enter => {
                // Linked work drills down through its ask's thread, a dropped ask's included;
                // unlinked work has no thread to show, so it opens its own text.
                return match node {
                    Node::Item(Item::Question(q)) => Some(Action::Answer(q)),
                    Node::Item(item) => match ask {
                        Some(ask) => Some(Action::OpenThread(ask)),
                        None => Some(Action::OpenText(item)),
                    },
                    Node::More(_) => None,
                    fold => {
                        self.toggle(&shape, fold);
                        None
                    }
                };
            }
            KeyCode::Char('J') | KeyCode::PageDown => self.detail_scroll += 3,
            KeyCode::Char('K') | KeyCode::PageUp => {
                self.detail_scroll = self.detail_scroll.saturating_sub(3)
            }
            KeyCode::Char('o') => {
                if let Node::Item(item) = node {
                    return Some(Action::OpenText(item));
                }
            }
            KeyCode::Char('a') => {
                return match node {
                    Node::Item(Item::Question(q)) => Some(Action::Answer(q)),
                    _ => cx
                        .model
                        .open_questions(ask?)
                        .next()
                        .map(|q| Action::Answer(q.id)),
                };
            }
            KeyCode::Char('m') => {
                return Some(Action::Compose {
                    ask: ask?,
                    text: String::new(),
                });
            }
            KeyCode::Char('c') => {
                if let Node::Item(item) = node {
                    return Some(Action::Jump(item));
                }
            }
            KeyCode::Char('s') => return Some(Action::JumpToSous(ask)),
            KeyCode::Char('e') => return Some(Action::OpenExplainer(ask?)),
            KeyCode::Char('E') => return Some(Action::RefreshExplainer(ask?)),
            _ => {}
        }
        None
    }

    /// Selects `item`'s row, unfolding what holds it, for the head chef's jump to an ID.
    pub fn jump_to(&mut self, item: &Item, cx: &Context) -> Selected {
        let model = cx.model;
        let shape = Shape::new(model);
        let ask = model.ask_of(item);
        let finished = matches!(item, Item::Ticket(id)
            if model.done.contains(id) && model.report_for(id).is_none());
        match item {
            Item::Ask(id) => self.unfold_to(&shape, *id),
            _ if finished => {
                self.unfold_to_finished(&shape, ask.filter(|a| model.ask(*a).is_some()))
            }
            _ => match shape.home(ask) {
                Some(home) => {
                    self.unfold_to(&shape, home);
                    self.set_open(Node::Item(Item::Ask(home)), true);
                }
                None => self.set_open(Node::Other, true),
            },
        }
        let rows = self.rows(&shape);
        let node = Node::Item(item.clone());
        let Some(index) = rows.iter().position(|r| r.node == node) else {
            return Selected::No;
        };
        self.select(&rows, index);
        self.ask = ask_of(model, &node);
        self.driven = true;
        if self.wide {
            Selected::WithDetail
        } else {
            Selected::Row
        }
    }

    /// The tree's keys for the hint line; the shell adds its own.
    pub fn hint(&self) -> &'static str {
        if self.wide {
            "↵ open · J/K scroll detail · o read · a answer · m message · c cook · s sous"
        } else {
            "↵ open · o read · a ans · m msg · c/s jump"
        }
    }

    /// The item the last frame showed in full, so the shell can fetch a report it lacks.
    pub fn detail(&self) -> Option<Item> {
        match &self.shown {
            Some(Node::Item(item)) if self.wide => Some(item.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{Choice, Source};
    use crate::board_ui::model::tests::{model, state};
    use crate::state::State;
    use ratatui::{Terminal, backend::TestBackend};
    use unicode_width::UnicodeWidthStr;

    fn screen(tree: &mut Tree, model: &Model, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let cx = Context {
            model,
            now: crate::pause::now(),
            fetched: &Default::default(),
            fetch_error: None,
        };
        terminal
            .draw(|frame| tree.draw(frame, frame.area(), &cx))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        crate::board_ui::model::tests::mask_ids(&text)
    }

    fn press(tree: &mut Tree, model: &Model, code: KeyCode) -> Option<Action> {
        let cx = Context {
            model,
            now: crate::pause::now(),
            fetched: &Default::default(),
            fetch_error: None,
        };
        tree.key(KeyEvent::from(code), &cx)
    }

    #[test]
    fn an_empty_board_still_jumps_to_the_sous() {
        let mut tree = Tree::default();
        let model = Model::default();
        assert_eq!(
            press(&mut tree, &model, KeyCode::Char('s')),
            Some(Action::JumpToSous(None))
        );
    }

    fn assert_has(text: &str, wants: &[&str]) {
        for want in wants {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
    }

    #[test]
    fn at_sixty_columns_questions_sit_under_their_ask_and_sous_work_is_magenta_not_yours() {
        let model = model(&state());
        let text = screen(&mut Tree::default(), &model, 60, 28);
        assert_has(
            &text,
            &[
                "waiting on you · waiting on the sous",
                "▾ A1 Fix the login bug",
                "›   ? Q1 Ship today, or wait for review?",
                "A head-chef message is queued for the sous",
                "#id qa Check the fix",
                "▾ A2 Add a test",
                "eng Write a failing test",
                "completed, unread",
                "No reply yet to \"Then fix it\"",
            ],
        );
        assert!(!text.contains("Old idea"), "dropped asks are folded away");
        let lines: Vec<_> = text.lines().collect();
        let at = |want: &str| lines.iter().position(|l| l.contains(want)).unwrap();
        assert!(at("? Q1 Ship today") < at("#id qa Check the fix"));
        assert!(
            at("#id qa Check the fix") < at("A2 Add a test"),
            "work before child asks"
        );
        assert!(lines.iter().all(|l| l.width() <= 60));
    }

    #[test]
    fn the_selection_lands_on_the_first_question_and_enter_answers_it() {
        let model = model(&state());
        let mut tree = Tree::default();
        screen(&mut tree, &model, 60, 28);
        assert_eq!(
            press(&mut tree, &model, KeyCode::Enter),
            Some(Action::Answer(crate::board::QuestionId(1)))
        );
        press(&mut tree, &model, KeyCode::Char('k'));
        assert_eq!(
            press(&mut tree, &model, KeyCode::Enter),
            Some(Action::OpenThread(AskId(1)))
        );
        press(&mut tree, &model, KeyCode::Tab);
        assert_eq!(
            press(&mut tree, &model, KeyCode::Char('a')),
            Some(Action::Answer(crate::board::QuestionId(1)))
        );
        assert_eq!(
            press(&mut tree, &model, KeyCode::Char('m')),
            Some(Action::Compose {
                ask: AskId(1),
                text: String::new()
            })
        );
    }

    fn options() -> Vec<Choice> {
        vec![
            Choice {
                label: "Left".into(),
                reason: "shorter".into(),
            },
            Choice {
                label: "Right".into(),
                reason: "safer".into(),
            },
        ]
    }

    /// Two top-level asks, the second with an open question.
    fn two_roots() -> State {
        let mut state = State::default();
        state.board.on = true;
        state
            .create_ask("First by rank", None, None, Source::HeadChef)
            .unwrap();
        let second = state
            .create_ask("Second by rank", None, None, Source::HeadChef)
            .unwrap();
        state
            .file_question(second, "Which way?", options(), 2)
            .unwrap();
        state
    }

    #[test]
    fn an_ask_with_an_open_question_floats_up_and_sinks_back_once_answered() {
        let mut state = two_roots();
        let mut tree = Tree::default();
        let text = screen(&mut tree, &model(&state), 120, 20);
        assert!(
            text.find("Second by rank") < text.find("First by rank"),
            "{text}"
        );
        assert!(
            !text.contains("rec Right"),
            "the card shows the recommendation"
        );
        state
            .answer_question(
                crate::board::QuestionId(1),
                &crate::board::Reply::Choice(2),
                crate::board::Via::Board,
            )
            .unwrap();
        let text = screen(&mut tree, &model(&state), 120, 20);
        assert!(
            text.find("First by rank") < text.find("Second by rank"),
            "{text}"
        );
        assert_has(&text, &["nothing waiting on you"]);
    }

    #[test]
    fn finished_work_folds_into_a_done_row_under_its_ask() {
        let mut state = state();
        for report in &mut state.reports {
            report.acknowledged = true;
        }
        let model = model(&state);
        let mut tree = Tree::default();
        let text = screen(&mut tree, &model, 60, 28);
        // A2's finished ticket under A2, the dropped root at the end of the tree.
        assert_has(
            &text,
            &["    ▾ A2 Add a test", "      ▸ done (1)", "\n  ▸ done (1)"],
        );
        assert!(!text.contains("Write a failing test"), "{text}");
        assert!(!text.contains("Old idea"), "{text}");
        while tree.selected != Some(Node::Done(Some(AskId(2)))) {
            press(&mut tree, &model, KeyCode::Down);
        }
        press(&mut tree, &model, KeyCode::Enter);
        let text = screen(&mut tree, &model, 60, 28);
        assert_has(
            &text,
            &["▾ done (1)", "#id eng Write a failing test", "done now"],
        );
        assert!(
            !text.contains("[A2] #id eng"),
            "under its ask, no tag\n{text}"
        );

        // A2 done: it moves into A1's done row, its ticket under it once unfolded.
        set_state(&mut state, AskId(2), crate::board::StateChange::Done);
        let model = crate::board_ui::model::tests::model(&state);
        // The selection, on A2's finished ticket, follows A2 into A1's done row.
        let text = screen(&mut tree, &model, 60, 28);
        assert_has(&text, &["    ▾ done (1)", "›     ▸ A2 Add a test"]);
        assert_eq!(
            tree.jump_to(&Item::Ticket(state.tickets[0].id.clone()), &cx(&model)),
            Selected::Row
        );
        let text = screen(&mut tree, &model, 60, 28);
        assert_has(
            &text,
            &[
                "  ▾ done (1)",
                "▾ A2 Add a test",
                "done",
                "› ",
                "#id eng Write a failing test",
            ],
        );
    }

    #[test]
    fn when_wide_the_selected_asks_live_thread_sits_beside_the_tree() {
        let model = model(&state());
        let mut tree = Tree::default();
        let text = screen(&mut tree, &model, 120, 30);
        assert_has(
            &text,
            &[
                "│",
                "Ship today (recommended)",
                "A1 Fix the login bug",
                "You: Any news?",
            ],
        );
        while tree.selected != Some(Node::Item(Item::Ask(AskId(2)))) {
            press(&mut tree, &model, KeyCode::Down);
        }
        let text = screen(&mut tree, &model, 120, 30);
        assert_has(&text, &["You: Then fix it", "Sous: Yes"]);
    }

    #[test]
    fn a_question_filed_after_the_board_opened_takes_the_selection_until_a_key() {
        let mut state = State::default();
        state.board.on = true;
        let ask = state
            .create_ask("Only ask", None, None, Source::HeadChef)
            .unwrap();
        let mut tree = Tree::default();
        screen(&mut tree, &model(&state), 60, 20);
        assert_eq!(tree.selected, Some(Node::Item(Item::Ask(ask))));
        let mut later = two_roots();
        screen(&mut tree, &model(&later), 60, 20);
        let q1 = Some(Node::Item(Item::Question(crate::board::QuestionId(1))));
        assert_eq!(tree.selected, q1);
        press(&mut tree, &model(&later), KeyCode::Char('k'));
        let moved = Some(Node::Item(Item::Ask(AskId(2))));
        assert_eq!(tree.selected, moved);
        later
            .file_question(AskId(1), "Another?", options(), 1)
            .unwrap();
        screen(&mut tree, &model(&later), 60, 20);
        assert_eq!(
            tree.selected, moved,
            "once he has moved, the head chef drives"
        );
    }

    fn cx(model: &Model) -> Context<'_> {
        Context {
            model,
            now: crate::pause::now(),
            fetched: &EMPTY,
            fetch_error: None,
        }
    }
    static EMPTY: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();

    #[test]
    fn a_jump_to_a_closed_ask_unfolds_its_done_row_and_shows_its_detail() {
        let model = model(&state());
        let mut tree = Tree::default();
        screen(&mut tree, &model, 120, 28);
        assert_eq!(
            tree.jump_to(&Item::Ask(AskId(3)), &cx(&model)),
            Selected::WithDetail
        );
        let text = screen(&mut tree, &model, 120, 28);
        assert_has(
            &text,
            &[
                "  ▾ done (1)",
                "›   · A3 Old idea",
                "│  A3 Old idea",
                "Dropped: not needed",
            ],
        );
    }

    #[test]
    fn enter_on_work_under_a_dropped_ask_opens_that_asks_thread() {
        let mut state = two_roots();
        let ticket = state.queue_ticket(crate::state::Ticket {
            cook: "eng".into(),
            text: "Work for a dropped ask".into(),
            ask: Some(AskId(1)),
            ..crate::state::Ticket::default()
        });
        set_state(
            &mut state,
            AskId(1),
            crate::board::StateChange::Drop("not needed".into()),
        );
        let model = model(&state);
        let mut tree = Tree::default();
        let text = screen(&mut tree, &model, 60, 20);
        assert_has(
            &text,
            &["[A1] #id eng Work for a dropped ask", "▸ done (1)"],
        );
        while tree.selected != Some(Node::Item(Item::Ticket(ticket.clone()))) {
            press(&mut tree, &model, KeyCode::Down);
        }
        assert_eq!(
            press(&mut tree, &model, KeyCode::Enter),
            Some(Action::OpenThread(AskId(1)))
        );
    }

    #[test]
    fn work_outside_the_tree_gathers_at_the_bottom_tagged_with_its_ask() {
        let mut state = two_roots();
        let ticket = state.queue_ticket(crate::state::Ticket {
            cook: "eng".into(),
            text: "From before the board".into(),
            ..crate::state::Ticket::default()
        });
        let model = model(&state);
        let mut tree = Tree::default();
        let text = screen(&mut tree, &model, 60, 20);
        assert_has(
            &text,
            &["▾ Other work", "[unlinked] #id eng From before the board"],
        );
        press(&mut tree, &model, KeyCode::Char('G'));
        assert_eq!(
            press(&mut tree, &model, KeyCode::Enter),
            Some(Action::OpenText(Item::Ticket(ticket)))
        );
        press(&mut tree, &model, KeyCode::Char('h'));
        assert_eq!(tree.selected, Some(Node::Other), "h goes up to the group");
        press(&mut tree, &model, KeyCode::Char('h'));
        assert!(!screen(&mut tree, &model, 60, 20).contains("From before"));
    }

    fn set_state(state: &mut State, ask: AskId, change: crate::board::StateChange) {
        let changes = crate::board::AskChanges {
            state: Some(change),
            ..Default::default()
        };
        state.update_ask(ask, &changes).unwrap();
    }

    #[test]
    fn top_level_asks_line_up_with_or_without_anything_under_them() {
        let mut state = two_roots();
        state
            .create_ask("Leaf", None, None, Source::HeadChef)
            .unwrap();
        let text = screen(&mut Tree::default(), &model(&state), 60, 20);
        let column = |id: &str| {
            let line = text.lines().find(|l| l.contains(id)).unwrap();
            line[..line.find(id).unwrap()].chars().count()
        };
        assert_eq!(column("A2 Second"), column("A3 Leaf"), "{text}");
        assert_has(&text, &["▾ A2 Second by rank", "· A3 Leaf"]);
    }

    #[test]
    fn a_done_row_counts_everything_it_holds_and_says_how_many_it_does_not_list() {
        let mut state = two_roots();
        for n in 0..(DONE_SHOWN + 3) {
            let id = state.queue_ticket(crate::state::Ticket {
                cook: "eng".into(),
                text: format!("Old task {n}"),
                ..crate::state::Ticket::default()
            });
            let t = state.tickets.iter_mut().find(|t| t.id == id).unwrap();
            t.status = "completed".into();
            t.finished_at = Some(u64::try_from(n).unwrap() + 1);
        }
        let model = model(&state);
        let mut tree = Tree::default();
        assert!(
            screen(&mut tree, &model, 60, 30).contains(&format!("▸ done ({})", DONE_SHOWN + 3))
        );
        press(&mut tree, &model, KeyCode::Char('G'));
        press(&mut tree, &model, KeyCode::Enter);
        let text = screen(&mut tree, &model, 60, 30);
        assert_has(&text, &["… 3 more", "Old task 10"]);
        assert!(!text.contains("Old task 0 "), "{text}");
        // The More row neither folds nor opens anything.
        press(&mut tree, &model, KeyCode::Char('G'));
        assert_eq!(tree.selected, Some(Node::More(None)));
        assert_eq!(press(&mut tree, &model, KeyCode::Enter), None);
        assert!(screen(&mut tree, &model, 60, 30).contains("… 3 more"));
    }

    #[test]
    fn a_done_row_stays_as_the_head_chef_folded_it_across_snapshots() {
        let mut state = two_roots();
        state
            .create_ask("Child", Some(AskId(1)), None, Source::HeadChef)
            .unwrap();
        set_state(&mut state, AskId(3), crate::board::StateChange::Done);
        set_state(&mut state, AskId(1), crate::board::StateChange::Done);
        let mut tree = Tree::default();
        let text = screen(&mut tree, &model(&state), 60, 20);
        assert!(text.contains("▸ done (1)"), "folded at first\n{text}");
        assert!(!text.contains("First by rank"), "{text}");
        press(&mut tree, &model(&state), KeyCode::Char('G'));
        assert_eq!(tree.selected, Some(Node::Done(None)));
        press(&mut tree, &model(&state), KeyCode::Char(' '));
        press(&mut tree, &model(&state), KeyCode::Down);
        press(&mut tree, &model(&state), KeyCode::Char(' '));
        let text = screen(&mut tree, &model(&state), 60, 20);
        assert_has(&text, &["▾ done (1)", "▾ A1 First by rank", "A3 Child"]);
        // Another ask finishing changes the board; what the head chef unfolded stays open.
        set_state(&mut state, AskId(2), crate::board::StateChange::Done);
        let text = screen(&mut tree, &model(&state), 60, 20);
        assert_has(&text, &["▾ done (2)", "A2 Second by rank", "A3 Child"]);
    }

    #[test]
    fn a_selected_ask_that_finishes_and_folds_away_keeps_the_selection_and_its_tag() {
        let mut state = two_roots();
        let child = state
            .create_ask("Child", Some(AskId(1)), None, Source::HeadChef)
            .unwrap();
        let ticket = state.queue_ticket(crate::state::Ticket {
            cook: "eng".into(),
            text: "Child work".into(),
            ask: Some(child),
            ..crate::state::Ticket::default()
        });
        let mut tree = Tree::default();
        screen(&mut tree, &model(&state), 60, 20);
        let wanted = Some(Node::Item(Item::Ticket(ticket.clone())));
        press(&mut tree, &model(&state), KeyCode::Char('g'));
        while tree.selected != wanted {
            press(&mut tree, &model(&state), KeyCode::Down);
        }
        // Meanwhile, as during a jump: the work finishes, is read, and both asks are done, so
        // the child folds away under its parent.
        state.report(&ticket, "DONE: finished".into(), "completed");
        for report in &mut state.reports {
            report.acknowledged = true;
        }
        set_state(&mut state, child, crate::board::StateChange::Done);
        set_state(&mut state, AskId(1), crate::board::StateChange::Done);
        let later = model(&state);
        let text = screen(&mut tree, &later, 60, 20);
        assert!(text.contains("› ") && text.contains("A3 Child"), "{text}");
        assert_eq!(
            press(&mut tree, &later, KeyCode::Char('s')),
            Some(Action::JumpToSous(Some(child)))
        );
    }

    #[test]
    fn live_work_under_a_done_ask_keeps_it_unfolded() {
        let mut state = two_roots();
        state.queue_ticket(crate::state::Ticket {
            cook: "eng".into(),
            text: "Late follow-up".into(),
            ask: Some(AskId(1)),
            ..crate::state::Ticket::default()
        });
        set_state(&mut state, AskId(1), crate::board::StateChange::Done);
        let text = screen(&mut Tree::default(), &model(&state), 60, 20);
        assert!(text.contains("eng Late follow-up"), "{text}");
    }

    #[test]
    fn enter_on_linked_work_opens_its_asks_thread_and_o_its_full_text() {
        let model = model(&state());
        let mut tree = Tree::default();
        screen(&mut tree, &model, 60, 28);
        let rows = tree.rows(&Shape::new(&model));
        let qa = rows
            .iter()
            .position(|r| match &r.node {
                Node::Item(Item::Ticket(t)) => model.ticket(t).unwrap().cook == "qa",
                _ => false,
            })
            .unwrap();
        tree.driven = true;
        tree.select(&rows, qa);
        let ticket = rows[qa].node.clone();
        assert_eq!(
            press(&mut tree, &model, KeyCode::Enter),
            Some(Action::OpenThread(AskId(1)))
        );
        let Node::Item(item) = ticket else {
            unreachable!()
        };
        assert_eq!(
            press(&mut tree, &model, KeyCode::Char('o')),
            Some(Action::OpenText(item))
        );
    }

    #[test]
    fn a_short_terminal_keeps_tree_rows_and_deep_asks_keep_their_titles() {
        let mut state = two_roots();
        let mut parent = AskId(2);
        for n in 0..9 {
            parent = state
                .create_ask(&format!("Level {n}"), Some(parent), None, Source::HeadChef)
                .unwrap();
        }
        let model = model(&state);
        let mut tree = Tree::default();
        let text = screen(&mut tree, &model, 60, 10);
        assert_has(
            &text,
            &["A2 Second by rank", "? Q1 Which way?", "A3 Level 0"],
        );
        assert!(
            !text.contains("──"),
            "no footer when it would cost tree rows\n{text}"
        );
        let text = screen(&mut tree, &model, 60, 30);
        assert_has(&text, &["Level 8"]);
        let deepest = text.lines().find(|l| l.contains("Level 8")).unwrap();
        assert!(
            deepest[..deepest.find("A11").unwrap()].chars().count() <= 2 + 2 * MAX_INDENT + 2,
            "{deepest}"
        );
    }

    #[test]
    fn a_tiny_area_goes_to_tree_rows_before_the_status_line() {
        let model = model(&two_roots());
        let text = screen(&mut Tree::default(), &model, 60, 1);
        assert!(text.contains("? Q1 Which way?"), "{text}");
        let text = screen(&mut Tree::default(), &model, 60, 3);
        assert!(!text.contains("waiting on you"), "{text}");
        assert_has(&text, &["A2 Second by rank", "? Q1 Which way?"]);
        let text = screen(&mut Tree::default(), &model, 60, 4);
        assert_has(&text, &["waiting on you", "? Q1 Which way?"]);
    }

    #[test]
    fn the_hint_and_the_shells_keys_fit_sixty_columns() {
        assert!(Tree::default().hint().width() + " · / id · q quit".width() <= 60);
    }

    #[test]
    fn the_selection_follows_its_row_when_a_snapshot_moves_it() {
        let mut state = two_roots();
        let mut tree = Tree::default();
        screen(&mut tree, &model(&state), 60, 20);
        press(&mut tree, &model(&state), KeyCode::Char('G'));
        assert_eq!(tree.selected, Some(Node::Item(Item::Ask(AskId(1)))));
        state
            .withdraw_question(crate::board::QuestionId(1), None)
            .unwrap();
        screen(&mut tree, &model(&state), 60, 20);
        assert_eq!(tree.selected, Some(Node::Item(Item::Ask(AskId(1)))));
        assert_eq!(tree.index, 0, "First by rank is back on top");
    }
}
