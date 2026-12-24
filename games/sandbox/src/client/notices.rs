//! The notifications of the player: what happened to the played country, and what the client has
//! to tell.
//!
//! The notifications the simulation raises live only in the one publication that carries them, and
//! a client that draws 60 frames a second misses most of them. So the history is derived from state
//! instead: the rows of `event_history` that are new since the last look, and the pending choices
//! that appeared or went. Only `event.chain_dropped`, which is no state, is read from the
//! publications (and may be missed when the game runs fast). A choice of the player cannot pass
//! unseen: the host stops the game at the tick it opens (see [`event_pause`](super::event_pause)).
//!
//! When the world goes back (the timeline, a loaded game), the notifications of what has not
//! happened yet in that world are taken out.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use parva_content::ContentDb;
use parva_host::Published;
use parva_l10n::{Arg, Localization};
use parva_rules::event::EventSet;
use parva_sim::{
    DenialValue, EVENT_NONE_OPTION, EventHistoryTable, PendingChoiceTable, RowId, Snapshot,
};
use parva_ui::NotificationView;

use super::commands::Status;
use super::strings::{EventText, country_name, date_text, event_text};
use crate::sim::commands::{id_from_raw, issuer_of};
use crate::sim::tables::{CountryId, CountryTable, ProvinceTable};

/// How many notifications are kept.
const KEPT: usize = 50;

/// The theme colour of a notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Something happened.
    Plain,
    /// The player has to act.
    Urgent,
    /// Something went well.
    Good,
}

impl Tone {
    fn token(self) -> &'static str {
        match self {
            Tone::Plain => "text",
            Tone::Urgent => "bad",
            Tone::Good => "good",
        }
    }
}

/// Something that stays wrong until its files are put right again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Problem {
    /// The content did not reload.
    Content,
    /// The UI definition did not reload.
    Interface,
    /// The translations did not reload.
    Translations,
}

impl Problem {
    /// The message that says it loads again.
    pub fn recovered_key(self) -> &'static str {
        match self {
            Problem::Content => "notice-swap-recovered",
            Problem::Interface => "notice-ui-recovered",
            Problem::Translations => "notice-l10n-recovered",
        }
    }
}

/// What a notification says; its text is made when it is shown, in the current language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// An event of the player's country happened.
    Fired {
        /// The definition.
        event: String,
        /// The country it happened to.
        country: u32,
        /// When.
        tick: u64,
    },
    /// An event waits for the player's choice.
    Waiting {
        /// The definition.
        event: String,
        /// The pending choice, as its raw row id.
        choice: u64,
        /// When the event happened.
        tick: u64,
    },
    /// A choice of the player was made (by them, or by the deadline).
    Resolved {
        /// The definition.
        event: String,
        /// The option taken.
        option: String,
        /// When.
        tick: u64,
    },
    /// An event chain was cut short.
    Dropped {
        /// The definition that was not queued.
        event: String,
        /// When it was told.
        tick: u64,
    },
    /// Something the client has to tell (a save, a reload).
    Client(Status),
}

impl NoticeKind {
    /// The day of the world it tells of; `None` for what the client did, which stays true
    /// whatever the world does.
    fn tick(&self) -> Option<u64> {
        match self {
            NoticeKind::Fired { tick, .. }
            | NoticeKind::Waiting { tick, .. }
            | NoticeKind::Resolved { tick, .. }
            | NoticeKind::Dropped { tick, .. } => Some(*tick),
            NoticeKind::Client(_) => None,
        }
    }
}

/// One notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// Identifies it in the list.
    pub id: u64,
    /// Its colour.
    pub tone: Tone,
    /// What it says.
    pub kind: NoticeKind,
}

/// What was seen last, to tell what is new.
#[derive(Debug)]
struct Seen {
    player: CountryId,
    history_seq: u64,
    /// The pending choices of the player: raw id to their definition and history row.
    pending: BTreeMap<u64, Pending>,
    tick: u64,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    def: u32,
    seq: u64,
    /// When the event happened.
    tick: u64,
}

/// The notifications, newest last.
#[derive(Debug, Default)]
pub struct NoticeLog {
    notices: VecDeque<Notice>,
    next_id: u64,
    seen: Option<Seen>,
    publication: Option<u64>,
    version: u64,
    replaced: bool,
}

impl NoticeLog {
    /// Changes whenever a notification was added.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The notifications, oldest first.
    pub fn notices(&self) -> impl Iterator<Item = &Notice> {
        self.notices.iter()
    }

    /// Adds a notification and returns its id.
    pub fn push(&mut self, tone: Tone, kind: NoticeKind) -> u64 {
        self.next_id += 1;
        self.version += 1;
        self.notices.push_back(Notice {
            id: self.next_id,
            tone,
            kind,
        });
        if self.notices.len() > KEPT {
            self.notices.pop_front();
        }
        self.next_id
    }

    /// Takes the notification `id` out; `false` when it is no longer kept.
    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.notices.len();
        self.notices.retain(|notice| notice.id != id);
        let removed = self.notices.len() != before;
        if removed {
            self.version += 1;
        }
        removed
    }

    /// Shows the notification that `choice` waits as settled (the player answered it).
    pub fn answered(&mut self, choice: u64) {
        self.set_waiting_tone(choice, Tone::Plain);
    }

    /// Shows the notification that `choice` waits as open again (the answer was not taken).
    pub fn reopened(&mut self, choice: u64) {
        self.set_waiting_tone(choice, Tone::Urgent);
    }

    fn set_waiting_tone(&mut self, raw: u64, tone: Tone) {
        for notice in &mut self.notices {
            if matches!(notice.kind, NoticeKind::Waiting { choice, .. } if choice == raw)
                && notice.tone != tone
            {
                notice.tone = tone;
                self.version += 1;
            }
        }
    }

    /// The world was replaced (a loaded game): what was in it is not news.
    pub fn world_replaced(&mut self) {
        self.seen = None;
        self.replaced = true;
    }

    /// Takes out what has not happened yet in a world that is at `tick`.
    fn forget_after(&mut self, tick: u64) {
        let before = self.notices.len();
        self.notices
            .retain(|notice| notice.kind.tick().is_none_or(|at| at <= tick));
        if self.notices.len() != before {
            self.version += 1;
        }
    }

    /// Adds what happened to `player` since the last call.
    pub fn observe(&mut self, published: &Published, player: CountryId, events: &EventSet) {
        let went_back = self
            .seen
            .as_ref()
            .is_some_and(|seen| published.tick < seen.tick);
        if std::mem::take(&mut self.replaced) || went_back {
            self.forget_after(published.tick);
        }
        self.observe_publication(published, player, events);
        let snapshot = &published.snapshot;
        if self
            .seen
            .as_ref()
            .is_some_and(|seen| seen.tick == published.tick && seen.player == player)
        {
            return;
        }
        let (Some(history), Some(pending)) = (
            snapshot.table::<EventHistoryTable>(),
            snapshot.table::<PendingChoiceTable>(),
        ) else {
            return;
        };
        let issuer = issuer_of(player).0;
        let waiting: BTreeMap<u64, Pending> = pending
            .ids()
            .filter_map(|id| pending.get(id).map(|choice| (id, choice)))
            .filter(|(_, choice)| choice.owner == issuer)
            .filter_map(|(id, choice)| {
                let row = history.get(choice.history)?;
                Some((
                    id.to_raw(),
                    Pending {
                        def: choice.def,
                        seq: row.seq,
                        tick: row.tick,
                    },
                ))
            })
            .collect();
        let previous = self
            .seen
            .take()
            .filter(|seen| seen.player == player && published.tick >= seen.tick);
        // The history only grows, and this runs every tick: only the rows that are new, and those
        // of the choices that went, are read in full.
        let since = previous.as_ref().map_or(u64::MAX, |seen| seen.history_seq);
        let gone: BTreeSet<u64> = previous
            .iter()
            .flat_map(|seen| &seen.pending)
            .filter(|(raw, _)| !waiting.contains_key(raw))
            .map(|(_, choice)| choice.seq)
            .collect();
        let mut newest = 0;
        let mut rows = Vec::new();
        for id in history.ids() {
            let Some(seq) = history.get_seq(id) else {
                continue;
            };
            newest = newest.max(seq);
            if (seq > since || gone.contains(&seq))
                && let Some(row) = history.get(id)
            {
                rows.push(row);
            }
        }
        rows.sort_by_key(|row| row.seq);
        if let Some(previous) = &previous {
            // Events without a choice that happened since the last look.
            for row in rows.iter().filter(|row| row.seq > previous.history_seq) {
                let Some(def) = events.get(row.def) else {
                    continue;
                };
                if !def.options().is_empty() {
                    continue;
                }
                if let Some(country) = players_row(snapshot, def.table(), row.scope, player) {
                    self.push(
                        Tone::Plain,
                        NoticeKind::Fired {
                            event: def.id().to_owned(),
                            country,
                            tick: row.tick,
                        },
                    );
                }
            }
            for (raw, choice) in &previous.pending {
                if waiting.contains_key(raw) {
                    continue;
                }
                self.answered(*raw);
                let taken = rows
                    .iter()
                    .find(|row| row.seq == choice.seq)
                    .filter(|row| row.option != EVENT_NONE_OPTION);
                if let (Some(def), Some(row)) = (events.get(choice.def), taken)
                    && let Some(option) = usize::try_from(row.option)
                        .ok()
                        .and_then(|index| def.options().get(index))
                {
                    self.push(
                        Tone::Good,
                        NoticeKind::Resolved {
                            event: def.id().to_owned(),
                            option: option.id().to_owned(),
                            tick: published.tick,
                        },
                    );
                }
            }
        }
        // New choices to make (also those a loaded game brought with it).
        for (raw, choice) in &waiting {
            let known = previous
                .as_ref()
                .is_some_and(|seen| seen.pending.contains_key(raw));
            if !known && let Some(def) = events.get(choice.def) {
                let kind = NoticeKind::Waiting {
                    event: def.id().to_owned(),
                    choice: *raw,
                    tick: choice.tick,
                };
                // Already told before the world went back to when it still waited.
                if self.notices.iter().any(|notice| notice.kind == kind) {
                    self.reopened(*raw);
                } else {
                    self.push(Tone::Urgent, kind);
                }
            }
        }
        self.seen = Some(Seen {
            player,
            history_seq: newest,
            pending: waiting,
            tick: published.tick,
        });
    }

    fn observe_publication(&mut self, published: &Published, player: CountryId, events: &EventSet) {
        if self.publication == Some(published.sequence) {
            return;
        }
        self.publication = Some(published.sequence);
        for note in &published.notifications {
            if note.key != "event.chain_dropped" {
                continue;
            }
            let ours = note
                .subjects
                .iter()
                .any(|subject| subject.table == "country" && subject.raw == player.to_raw());
            if !ours {
                continue;
            }
            let event = note.params.iter().find_map(|(name, value)| match value {
                DenialValue::Text(id) if name == "event" && events.index_of(id).is_some() => {
                    Some(id.clone())
                }
                _ => None,
            });
            if let Some(event) = event {
                let tick = published.tick;
                self.push(Tone::Urgent, NoticeKind::Dropped { event, tick });
            }
        }
    }

    /// The list as the notification widget shows it.
    pub fn views(
        &self,
        l10n: &Localization,
        db: &ContentDb,
        snapshot: &Snapshot,
    ) -> Vec<NotificationView> {
        self.notices
            .iter()
            .map(|notice| NotificationView {
                id: notice.id,
                text: render(&notice.kind, l10n, db, snapshot),
                tone: notice.tone.token().to_owned(),
            })
            .collect()
    }
}

/// The tag of the country an event's scope row belongs to, when that is the player's.
fn players_row(snapshot: &Snapshot, table: &str, scope: u64, player: CountryId) -> Option<u32> {
    let country = match table {
        "country" => id_from_raw::<CountryId>(scope),
        "province" => snapshot
            .table::<ProvinceTable>()?
            .get_owner(id_from_raw(scope))?,
        _ => return None,
    };
    if country != player {
        return None;
    }
    snapshot.table::<CountryTable>()?.get_tag(country)
}

fn render(kind: &NoticeKind, l10n: &Localization, db: &ContentDb, snapshot: &Snapshot) -> String {
    let event_title = |id: &str| event_text(l10n, db, id, EventText::Title, &[]);
    let date = |tick: u64| Arg::Text(date_text(l10n, tick));
    match kind {
        NoticeKind::Fired {
            event,
            country,
            tick,
        } => l10n.format(
            "notice-fired",
            &[
                ("date", date(*tick)),
                ("event", Arg::Text(event_title(event))),
                ("country", Arg::Text(country_name(l10n, db, *country))),
            ],
        ),
        NoticeKind::Waiting { event, tick, .. } => l10n.format(
            "notice-choice",
            &[
                ("date", date(*tick)),
                ("event", Arg::Text(event_title(event))),
            ],
        ),
        NoticeKind::Resolved {
            event,
            option,
            tick,
        } => l10n.format(
            "notice-resolved",
            &[
                ("date", date(*tick)),
                ("event", Arg::Text(event_title(event))),
                (
                    "option",
                    Arg::Text(event_text(l10n, db, event, EventText::Option(option), &[])),
                ),
            ],
        ),
        NoticeKind::Dropped { event, .. } => l10n.format(
            "notice-dropped",
            &[("event", Arg::Text(event_title(event)))],
        ),
        NoticeKind::Client(status) => status.render(l10n, db, snapshot),
    }
}
