//! Tree: the ranked ask tree with questions inline under the ask they block, and the selected
//! ask's thread beside it when wide.
//!
//! Under each ask sit, in order: its open questions, what the sous owes on it, its cooks'
//! working, queued and unread tickets, its child asks, and its finished tickets folded into one
//! row. Among siblings an ask with an open question anywhere below it floats up and a done ask
//! sinks; rank order holds otherwise. Work whose ask is not in the tree (unlinked, or under a
//! dropped ask) gathers in one group at the bottom, each row tagged with its ask.
//!
//! The rows are rebuilt from the model on every draw and key. The layout keeps only what the
//! head chef chose: the selected row, which rows he folded or unfolded, and the scroll offset.

use crate::board::{AskId, AskState, Source};
use crate::board_ui::{
    Action, Context, Layout,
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
/// From this width the selected ask's thread sits beside the tree.
const WIDE: u16 = 100;
/// The footer's height under the tree when narrow, its rule included.
const FOOTER: u16 = 5;
/// The most rows the card above the thread takes when wide, its rule included.
const SIDE_CARD: usize = 8;
/// The widest a ticket's summary gets in a card.
const SUMMARY: usize = 100;

pub fn new() -> Box<dyn Layout> {
    Box::new(Tree::default())
}

#[derive(Default)]
struct Tree {
    selected: Option<Node>,
    /// The selected row's position, for when its node goes away.
    index: usize,
    /// Set by the head chef's first key. Until then the selection rests on the first open
    /// question, so one arriving after the board opened is where he lands.
    driven: bool,
    /// Nodes the head chef folded or unfolded, away from their default.
    toggled: Vec<Node>,
    /// The first tree line shown.
    scroll: usize,
}

/// One selectable row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Item(Item),
    /// The folded finished tickets of an ask, or of the bottom group.
    Done(Option<AskId>),
    /// The group of work whose ask is not in the tree.
    Other,
}

struct Row {
    node: Node,
    depth: usize,
}

/// The tree's shape for one model: which asks it shows and their sorted children.
struct Shape<'m> {
    model: &'m Model,
    shown: HashSet<AskId>,
    /// Children by parent, `None` for the roots, in display order.
    kids: HashMap<Option<AskId>, Vec<AskId>>,
}

impl<'m> Shape<'m> {
    fn new(model: &'m Model) -> Shape<'m> {
        let shown: HashSet<AskId> = model.shown_asks().map(|a| a.ask.id).collect();
        let mut kids: HashMap<Option<AskId>, Vec<AskId>> = HashMap::new();
        // An ask under a dropped one has nowhere to hang, so it becomes a root.
        for a in model.shown_asks() {
            let parent = a.ask.parent.filter(|p| shown.contains(p));
            kids.entry(parent).or_default().push(a.ask.id);
        }
        let mut shape = Shape { model, shown, kids };
        let waiting: HashSet<AskId> = shape
            .shown
            .iter()
            .copied()
            .filter(|a| shape.needs_you(*a))
            .collect();
        for siblings in shape.kids.values_mut() {
            siblings.sort_by_key(|a| {
                let done = model.ask(*a).is_some_and(|r| r.ask.state == AskState::Done);
                (!waiting.contains(a), done)
            });
        }
        shape
    }

    fn children(&self, ask: Option<AskId>) -> &[AskId] {
        self.kids.get(&ask).map_or(&[], Vec::as_slice)
    }

    /// Where an item with this ask sits: under the ask, or in the bottom group (`None`).
    fn home(&self, ask: Option<AskId>) -> Option<AskId> {
        ask.filter(|a| self.shown.contains(a))
    }

    fn subtree(&self, ask: AskId, test: &dyn Fn(AskId) -> bool) -> bool {
        test(ask)
            || self
                .children(Some(ask))
                .iter()
                .any(|c| self.subtree(*c, test))
    }

    /// An open question on the ask or anywhere below it.
    fn needs_you(&self, ask: AskId) -> bool {
        self.subtree(ask, &|a| self.model.ask(a).is_some_and(|r| r.waiting))
    }

    /// Something the sous owes on the ask or anywhere below it.
    fn owes(&self, ask: AskId) -> bool {
        self.subtree(ask, &|a| {
            self.model.owed.iter().any(|o| self.home(o.ask) == Some(a))
        })
    }

    /// Something still open on the ask or below it.
    fn open_below(&self, ask: AskId) -> bool {
        self.subtree(ask, &|a| {
            self.model
                .ask(a)
                .is_some_and(|r| r.ask.state == AskState::Open)
        })
    }

    /// Nothing to fold under the ask: no child asks, questions or work.
    fn is_empty(&self, ask: AskId) -> bool {
        let (live, done) = self.leaves(Some(ask));
        self.children(Some(ask)).is_empty() && live.is_empty() && done.is_empty()
    }

    /// What sits at the top of `home` before its child asks, and its finished tickets for the
    /// Done row, newest first.
    fn leaves(&self, home: Option<AskId>) -> (Vec<Node>, Vec<String>) {
        let model = self.model;
        let mut live = Vec::new();
        if let Some(ask) = home {
            live.extend(
                model
                    .open_questions(ask)
                    .map(|q| Node::Item(Item::Question(q.id))),
            );
        }
        let here = |id: &String| self.home(model.ticket(id).and_then(|t| t.ask)) == home;
        live.extend(
            model
                .owed
                .iter()
                .filter(|o| self.home(o.ask) == home && !shown_on_ticket(model, o))
                .map(|o| Node::Item(o.item.clone())),
        );
        let tickets = model
            .working
            .iter()
            .chain(&model.queued)
            .filter(|t| here(t));
        live.extend(tickets.map(|t| Node::Item(Item::Ticket(t.clone()))));
        let (unread, done): (Vec<_>, Vec<_>) = model
            .done
            .iter()
            .filter(|t| here(t))
            .cloned()
            .partition(|t| model.report_for(t).is_some());
        live.extend(unread.into_iter().map(|t| Node::Item(Item::Ticket(t))));
        (live, done)
    }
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

/// Why the cook on a working ticket is blocked, when it is.
fn blocked_on<'m>(model: &'m Model, ticket: &str) -> Option<&'m str> {
    model
        .agents
        .iter()
        .find(|a| a.active.as_deref() == Some(ticket))
        .and_then(|a| a.blocked.as_deref())
}

impl Tree {
    fn open(&self, shape: &Shape, node: &Node) -> bool {
        let default = match node {
            Node::Item(Item::Ask(id)) => shape.open_below(*id),
            Node::Done(_) => false,
            _ => true,
        };
        default != self.toggled.contains(node)
    }

    fn toggle(&mut self, node: Node) {
        match self.toggled.iter().position(|n| *n == node) {
            Some(at) => {
                self.toggled.remove(at);
            }
            None => self.toggled.push(node),
        }
    }

    fn rows(&self, shape: &Shape) -> Vec<Row> {
        let mut rows = Vec::new();
        for ask in shape.children(None) {
            self.push_ask(shape, *ask, 0, &mut rows);
        }
        let (live, done) = shape.leaves(None);
        if !live.is_empty() || !done.is_empty() {
            rows.push(Row {
                node: Node::Other,
                depth: 0,
            });
            if self.open(shape, &Node::Other) {
                self.push_leaves(shape, None, live, done, 1, &mut rows);
            }
        }
        rows
    }

    fn push_ask(&self, shape: &Shape, ask: AskId, depth: usize, rows: &mut Vec<Row>) {
        let node = Node::Item(Item::Ask(ask));
        let open = self.open(shape, &node);
        rows.push(Row { node, depth });
        if !open {
            return;
        }
        let (live, done) = shape.leaves(Some(ask));
        self.push_leaves(shape, Some(ask), live, Vec::new(), depth + 1, rows);
        for child in shape.children(Some(ask)) {
            self.push_ask(shape, *child, depth + 1, rows);
        }
        self.push_leaves(shape, Some(ask), Vec::new(), done, depth + 1, rows);
    }

    fn push_leaves(
        &self,
        shape: &Shape,
        home: Option<AskId>,
        live: Vec<Node>,
        done: Vec<String>,
        depth: usize,
        rows: &mut Vec<Row>,
    ) {
        rows.extend(live.into_iter().map(|node| Row { node, depth }));
        if done.is_empty() {
            return;
        }
        let fold = Node::Done(home);
        let open = self.open(shape, &fold);
        rows.push(Row { node: fold, depth });
        if open {
            rows.extend(done.into_iter().take(DONE_SHOWN).map(|t| Row {
                node: Node::Item(Item::Ticket(t)),
                depth: depth + 1,
            }));
        }
    }

    /// The selected row after a snapshot may have moved or removed it.
    fn resolve(&mut self, rows: &[Row]) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let question = rows
            .iter()
            .position(|r| matches!(r.node, Node::Item(Item::Question(_))));
        if let Some(question) = question.filter(|_| !self.driven) {
            self.select(rows, question);
        }
        let index = self
            .selected
            .as_ref()
            .and_then(|node| rows.iter().position(|r| &r.node == node))
            .unwrap_or(self.index.min(rows.len() - 1));
        self.select(rows, index);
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

/// The status line: what needs the head chef, then what waits on the sous.
fn status(model: &Model) -> Line<'static> {
    let mut spans = match model.waiting.len() {
        0 => vec![Span::styled("nothing needs you", DIM)],
        1 => vec![Span::styled("1 needs you", YOU.patch(BOLD))],
        n => vec![Span::styled(format!("{n} need you"), YOU.patch(BOLD))],
    };
    if !model.owed.is_empty() {
        spans.push(Span::styled(" · ", DIM));
        let n = model.owed.len();
        spans.push(Span::styled(format!("{n} waiting on sous"), SOUS));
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
    let mut left = vec![Span::raw("  ".repeat(row.depth))];
    let fold = |open: bool| Span::styled(if open { "▾ " } else { "▸ " }, DIM);
    let right = match &row.node {
        Node::Item(Item::Ask(id)) => {
            let Some(a) = model.ask(*id) else {
                return Line::default();
            };
            let open = tree.open(shape, &row.node);
            if shape.is_empty(*id) {
                left.push(Span::raw("  "));
            } else {
                left.push(fold(open));
            }
            left.push(Span::styled(format!("{id} "), DIM));
            let title = if row.depth == 0 { BOLD } else { Style::new() };
            left.push(Span::styled(a.ask.title.clone(), title));
            if !open && shape.needs_you(*id) {
                Some(Span::styled("needs you", YOU))
            } else if !open && shape.owes(*id) {
                Some(Span::styled("on sous", SOUS))
            } else if a.ask.state == AskState::Done {
                Some(Span::styled("done", DONE))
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
            left.push(Span::styled(first_line(&q.text).to_owned(), YOU));
            let recommended = q.recommend.checked_sub(1).and_then(|n| q.options.get(n));
            recommended
                .filter(|_| width >= 64)
                .map(|c| Span::styled(widgets::truncate(&format!("rec {}", c.label), 20), DIM))
        }
        Node::Item(Item::Ticket(id)) => {
            let Some(t) = model.ticket(id) else {
                return Line::default();
            };
            if shape.home(t.ask).is_none() {
                left.push(Span::styled(format!("{} ", ask_tag(t.ask)), DIM));
            }
            left.push(Span::styled(format!("{} ", t.cook), DIM));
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
            left.push(Span::styled(owed_text(model, owed, now), SOUS));
            None
        }
        Node::Done(home) => {
            let open = tree.open(shape, &row.node);
            let (_, done) = shape.leaves(*home);
            left.push(fold(open));
            left.push(Span::styled(format!("{} done", done.len()), DIM));
            let newest = done.first().and_then(|t| model.ticket(t)?.finished_at);
            newest.map(|at| Span::styled(age(now, at), DIM))
        }
        Node::Other => {
            left.push(fold(tree.open(shape, &row.node)));
            left.push(Span::styled("Other work", BOLD));
            Some(Span::styled("unlinked or dropped asks", DIM))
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
        "delivering" | "delivered" if blocked_on(model, &t.id).is_some() => {
            Span::styled("blocked", SOUS)
        }
        "delivering" | "delivered" => {
            Span::styled(format!("working{}", since(t.started_at)), WORKING)
        }
        outcome if model.report_for(&t.id).is_some() => {
            Span::styled(format!("{outcome}, unread"), SOUS)
        }
        "completed" => Span::styled(format!("done{}", since(t.finished_at)), DONE),
        outcome => Span::raw(format!("{outcome}{}", since(t.finished_at))),
    }
}

/// A few lines about the selected row, for the footer or above the thread.
fn card(cx: &Context, shape: &Shape, node: &Node) -> Vec<Line<'static>> {
    let model = cx.model;
    match node {
        Node::Item(item @ Item::Ticket(id)) => {
            let mut lines = widgets::card(cx, item);
            // A ticket's first line can be a paragraph; its full text is one Enter away.
            if let Some(summary) = lines.first_mut() {
                for span in &mut summary.spans {
                    span.content = widgets::truncate(&span.content, SUMMARY).into();
                }
            }
            let owed = if let Some(reason) = blocked_on(model, id) {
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
        Node::Done(home) => {
            let (_, done) = shape.leaves(*home);
            let s = if done.len() == 1 { "" } else { "s" };
            vec![
                Line::from(Span::styled(
                    format!("{} finished ticket{s}", done.len()),
                    BOLD,
                )),
                Line::from(Span::styled("Space to show or fold them", DIM)),
            ]
        }
        Node::Other => vec![
            Line::from(Span::styled("Other work", BOLD)),
            Line::from(Span::styled(
                "Tickets from before the board, and work under dropped asks",
                DIM,
            )),
        ],
    }
}

/// The ask a row belongs to.
fn ask_of(model: &Model, node: &Node) -> Option<AskId> {
    match node {
        Node::Item(item) => model.ask_of(item),
        Node::Done(home) => *home,
        Node::Other => None,
    }
}

impl Tree {
    fn draw_tree(&mut self, frame: &mut Frame, area: Rect, shape: &Shape, rows: &[Row], now: u64) {
        let selected = self.resolve(rows);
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

impl Layout for Tree {
    fn draw(&mut self, frame: &mut Frame, area: Rect, cx: &Context) {
        let shape = Shape::new(cx.model);
        let rows = self.rows(&shape);
        let [top, _, body] = Split::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(status(cx.model)), top);
        let selected = self.resolve(&rows).map(|i| rows[i].node.clone());
        if area.width >= WIDE {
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
                draw_side(frame, side, cx, &shape, &node);
            }
        } else {
            let [tree, footer] =
                Split::vertical([Constraint::Fill(1), Constraint::Length(FOOTER)]).areas(body);
            self.draw_tree(frame, tree, &shape, &rows, cx.now);
            if let Some(node) = selected {
                frame.render_widget(
                    Paragraph::new(card(cx, &shape, &node))
                        .block(Block::default().borders(Borders::TOP).border_style(DIM))
                        .wrap(Wrap { trim: true }),
                    footer,
                );
            }
        }
    }

    fn key(&mut self, key: KeyEvent, cx: &Context) -> Option<Action> {
        let shape = Shape::new(cx.model);
        let rows = self.rows(&shape);
        let index = self.resolve(&rows)?;
        self.driven = true;
        let node = rows[index].node.clone();
        let ask = ask_of(cx.model, &node);
        let foldable = !matches!(node, Node::Item(ref item) if !matches!(item, Item::Ask(_)));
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
            KeyCode::Char(' ') if foldable => self.toggle(node),
            KeyCode::Right | KeyCode::Char('l') if foldable && !self.open(&shape, &node) => {
                self.toggle(node);
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if foldable && self.open(&shape, &node) {
                    self.toggle(node);
                } else if let Some(parent) = Tree::parent(&rows, index) {
                    self.select(&rows, parent);
                }
            }
            KeyCode::Enter => {
                return match node {
                    Node::Item(Item::Question(q)) => Some(Action::Answer(q)),
                    Node::Item(Item::Ask(_) | Item::Entry(_)) if ask.is_some() => {
                        ask.map(Action::OpenThread)
                    }
                    Node::Item(item) => Some(Action::OpenText(item)),
                    fold => {
                        self.toggle(fold);
                        None
                    }
                };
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

    fn hint(&self) -> &'static str {
        "Enter open · a answer · m msg · Tab question · Space fold · c/s jump"
    }
}

/// The right-hand side when wide: a card for the selected row unless it is an ask, then its
/// ask's live thread.
fn draw_side(frame: &mut Frame, area: Rect, cx: &Context, shape: &Shape, node: &Node) {
    let ask = ask_of(cx.model, node);
    let card = match node {
        Node::Item(Item::Ask(_)) => Vec::new(),
        node => card(cx, shape, node),
    };
    let card_height = if card.is_empty() {
        0
    } else {
        let width = usize::from(area.width.max(1));
        let wrapped: usize = card.iter().map(|l| l.width().div_ceil(width).max(1)).sum();
        u16::try_from((wrapped + 1).min(SIDE_CARD)).unwrap_or(u16::MAX)
    };
    let [top, thread] =
        Split::vertical([Constraint::Length(card_height), Constraint::Fill(1)]).areas(area);
    if !card.is_empty() {
        frame.render_widget(
            Paragraph::new(card)
                .block(Block::default().borders(Borders::BOTTOM).border_style(DIM))
                .wrap(Wrap { trim: true }),
            top,
        );
    }
    if let Some(ask) = ask {
        let thread = Rect {
            y: thread.y + u16::from(card_height > 0),
            height: thread.height.saturating_sub(u16::from(card_height > 0)),
            ..thread
        };
        widgets::draw_thread(frame, thread, cx, ask, None);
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
        };
        terminal
            .draw(|frame| tree.draw(frame, frame.area(), &cx))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(tree: &mut Tree, model: &Model, code: KeyCode) -> Option<Action> {
        let cx = Context {
            model,
            now: crate::pause::now(),
        };
        tree.key(KeyEvent::from(code), &cx)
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
                "1 needs you · 3 waiting on sous",
                "▾ A1 Fix the login bug",
                "›   ? Ship today, or wait for review?",
                "A head-chef message is queued for the sous",
                "qa Check the fix",
                "▾ A2 Add a test",
                "eng Write a failing test",
                "completed, unread",
                "No reply yet to \"Then fix it\"",
            ],
        );
        assert!(!text.contains("Old idea"), "dropped asks are folded away");
        let lines: Vec<_> = text.lines().collect();
        let at = |want: &str| lines.iter().position(|l| l.contains(want)).unwrap();
        assert!(at("? Ship today") < at("qa Check the fix"));
        assert!(
            at("qa Check the fix") < at("A2 Add a test"),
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
        assert_has(&text, &["rec Right"]);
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
        assert_has(&text, &["nothing needs you"]);
    }

    #[test]
    fn read_finished_tickets_fold_into_one_done_row_per_ask() {
        let mut state = state();
        for report in &mut state.reports {
            report.acknowledged = true;
        }
        let model = model(&state);
        let mut tree = Tree::default();
        let text = screen(&mut tree, &model, 60, 28);
        assert_has(&text, &["▸ 1 done"]);
        assert!(!text.contains("Write a failing test"), "{text}");
        tree.select(&tree.rows(&Shape::new(&model)), 0);
        while !matches!(tree.selected, Some(Node::Done(_))) {
            press(&mut tree, &model, KeyCode::Down);
        }
        press(&mut tree, &model, KeyCode::Char(' '));
        let text = screen(&mut tree, &model, 60, 28);
        assert_has(&text, &["▾ 1 done", "eng Write a failing test", "done now"]);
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
            &["▾ Other work", "[unlinked] eng From before the board"],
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
