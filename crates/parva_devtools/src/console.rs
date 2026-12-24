//! The debug console: a line of text in, a command to the simulation out.
//!
//! The console writes nothing to the world. A verb a game registers turns its words into a typed
//! command and submits it through the [`HostView`](parva_host::HostView), the same queue and the
//! same two-stage validation as the player's (ADR-011); the command shows up in the command log at its
//! tick boundary like any other. What the verb answers is what the console prints: a short
//! confirmation, or why nothing was submitted.
//!
//! The console owns no verbs of the game. A game registers them through [`ConsoleHandler`] (the
//! same pattern as the table inspector's [`EditHandler`](crate::EditHandler)), so the sequence
//! numbers of the issuer it uses stay in the game's hands. Two built-ins exist: `help` and `clear`.

use parva_host::{HostView, Published};

use crate::panel::{Panel, PanelCx, guarded};

/// A verb a game's console understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsoleVerb {
    /// The word typed first.
    pub name: &'static str,
    /// The arguments it takes, as written in `help` (`<country> <rate>`).
    pub usage: &'static str,
    /// One line on what it does.
    pub summary: &'static str,
}

/// What a verb sees while it runs.
pub struct ConsoleCx<'a> {
    /// Submit commands here.
    pub view: &'a HostView,
    /// The newest published state, for reading names and rows.
    pub published: &'a Published,
}

/// The verbs of a game.
pub trait ConsoleHandler {
    /// Every verb the handler runs, in the order `help` lists them.
    fn verbs(&self) -> Vec<ConsoleVerb>;

    /// Runs `verb` with `args`. `Ok` is the confirmation to print, `Err` the reason nothing was
    /// submitted (a bad argument, a command the simulation refused).
    ///
    /// # Errors
    ///
    /// The reason the verb did nothing.
    fn run(&mut self, cx: &ConsoleCx<'_>, verb: &str, args: &[String]) -> Result<String, String>;
}

/// A [`ConsoleHandler`] with no verbs: only the built-ins work.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoVerbs;

impl ConsoleHandler for NoVerbs {
    fn verbs(&self) -> Vec<ConsoleVerb> {
        Vec::new()
    }

    fn run(&mut self, _cx: &ConsoleCx<'_>, verb: &str, _args: &[String]) -> Result<String, String> {
        Err(format!("unknown command `{verb}`"))
    }
}

/// The verbs the console itself runs.
pub const BUILT_INS: [ConsoleVerb; 2] = [
    ConsoleVerb {
        name: "help",
        usage: "[command]",
        summary: "lists the commands, or says how to use one",
    },
    ConsoleVerb {
        name: "clear",
        usage: "",
        summary: "clears the console",
    },
];

/// The most lines the console keeps.
pub const MAX_LINES: usize = 400;
/// The most input lines the history keeps.
pub const MAX_HISTORY: usize = 100;
/// The longest line the console runs.
pub const MAX_LINE_BYTES: usize = 1024;

/// One line run in the console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleLine {
    /// The tick the simulation was at.
    pub tick: u64,
    /// What was typed.
    pub input: String,
    /// What came of it: the confirmation, or why nothing happened.
    pub result: Result<String, String>,
}

/// Splits a line into words. Words are separated by spaces; `"..."` and `'...'` hold spaces, and
/// inside double quotes `\"` and `\\` are the characters themselves.
///
/// # Errors
///
/// An unterminated quote.
pub fn tokenize(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            quote @ ('"' | '\'') => {
                in_word = true;
                loop {
                    match chars.next() {
                        None => return Err(format!("a {quote} quote is not closed")),
                        Some(c) if c == quote => break,
                        Some('\\') if quote == '"' => match chars.next() {
                            Some(escaped @ ('"' | '\\')) => word.push(escaped),
                            Some(other) => {
                                word.push('\\');
                                word.push(other);
                            }
                            None => return Err("a \" quote is not closed".to_owned()),
                        },
                        Some(c) => word.push(c),
                    }
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// The text `input` completes to: the longest prefix shared by every verb that starts with it.
/// `None` when no verb starts with it or it already is that prefix.
pub fn complete(input: &str, verbs: &[ConsoleVerb]) -> Option<String> {
    if input.is_empty() || input.contains(char::is_whitespace) {
        return None;
    }
    let mut matching = verbs.iter().filter(|verb| verb.name.starts_with(input));
    let first = matching.next()?.name;
    let mut common = first.len();
    for verb in matching {
        // By characters, so that the cut never falls inside one.
        common = first[..common]
            .char_indices()
            .zip(verb.name.chars())
            .take_while(|((_, a), b)| a == b)
            .last()
            .map_or(0, |((at, a), _)| at + a.len_utf8());
    }
    (common > input.len()).then(|| first[..common].to_owned())
}

/// The console: its lines, its history and the handler that runs the game's verbs.
pub struct Console {
    handler: Box<dyn ConsoleHandler>,
    lines: Vec<ConsoleLine>,
    history: Vec<String>,
}

impl Console {
    /// A console that runs `handler`'s verbs next to the built-ins.
    pub fn new(handler: Box<dyn ConsoleHandler>) -> Console {
        Console {
            handler,
            lines: Vec::new(),
            history: Vec::new(),
        }
    }

    /// The lines run so far, oldest first.
    pub fn lines(&self) -> &[ConsoleLine] {
        &self.lines
    }

    /// The input lines typed so far, oldest first.
    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Every verb: the built-ins, then the game's.
    pub fn verbs(&self) -> Vec<ConsoleVerb> {
        let mut verbs = BUILT_INS.to_vec();
        verbs.extend(
            self.handler
                .verbs()
                .into_iter()
                .filter(|verb| !BUILT_INS.iter().any(|built| built.name == verb.name)),
        );
        verbs
    }

    /// Runs one line. Returns what came of it (also appended to [`Console::lines`]); `None` for an
    /// empty line and for `clear`, which leaves nothing to show.
    pub fn execute(&mut self, line: &str, cx: &ConsoleCx<'_>) -> Option<ConsoleLine> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        if self.history.last().map(String::as_str) != Some(trimmed) {
            self.history.push(trimmed.to_owned());
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
        }
        let words = if trimmed.len() > MAX_LINE_BYTES {
            Err(format!("a line is at most {MAX_LINE_BYTES} bytes"))
        } else {
            tokenize(trimmed)
        };
        if words
            .as_ref()
            .is_ok_and(|words| words.first().map(String::as_str) == Some("clear"))
        {
            self.lines.clear();
            return None;
        }
        let result = words.and_then(|words| self.run_words(&words, cx));
        let entry = ConsoleLine {
            tick: cx.published.tick,
            input: trimmed.to_owned(),
            result,
        };
        self.lines.push(entry.clone());
        if self.lines.len() > MAX_LINES {
            self.lines.remove(0);
        }
        Some(entry)
    }

    fn run_words(&mut self, words: &[String], cx: &ConsoleCx<'_>) -> Result<String, String> {
        let Some((verb, args)) = words.split_first() else {
            return Ok(String::new());
        };
        match verb.as_str() {
            "help" => self.help(args.first().map(String::as_str)),
            _ => {
                if !self.verbs().iter().any(|known| known.name == verb) {
                    return Err(format!("unknown command `{verb}`; `help` lists them"));
                }
                // A verb is a game's code: a panic in it ends the line, not the console.
                match guarded(|| self.handler.run(cx, verb, args)) {
                    Ok(result) => result,
                    Err(message) => Err(format!("the `{verb}` command panicked: {message}")),
                }
            }
        }
    }

    fn help(&self, verb: Option<&str>) -> Result<String, String> {
        let verbs = self.verbs();
        match verb {
            Some(name) => verbs
                .iter()
                .find(|verb| verb.name == name)
                .map(|verb| {
                    if verb.usage.is_empty() {
                        format!("{}: {}", verb.name, verb.summary)
                    } else {
                        format!("{} {}: {}", verb.name, verb.usage, verb.summary)
                    }
                })
                .ok_or_else(|| format!("unknown command `{name}`")),
            None => Ok(verbs
                .iter()
                .map(|verb| format!("{:<14} {}", verb.name, verb.summary))
                .collect::<Vec<_>>()
                .join("\n")),
        }
    }
}

/// The console tab.
pub struct ConsolePanel {
    console: Console,
    input: String,
    cursor: Option<usize>,
    refocus: bool,
}

impl ConsolePanel {
    /// A console panel that runs `handler`'s verbs.
    pub fn new(handler: Box<dyn ConsoleHandler>) -> ConsolePanel {
        ConsolePanel {
            console: Console::new(handler),
            input: String::new(),
            cursor: None,
            refocus: false,
        }
    }

    /// The console behind the panel.
    pub fn console(&self) -> &Console {
        &self.console
    }

    fn recall(&mut self, older: bool) {
        let history = self.console.history();
        if history.is_empty() {
            return;
        }
        let next = match (self.cursor, older) {
            (None, true) => Some(history.len() - 1),
            (Some(at), true) => Some(at.saturating_sub(1)),
            (Some(at), false) if at + 1 < history.len() => Some(at + 1),
            (Some(_), false) | (None, false) => None,
        };
        self.cursor = next;
        self.input = next.map(|at| history[at].clone()).unwrap_or_default();
    }
}

impl Panel for ConsolePanel {
    fn title(&self) -> &str {
        "Console"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        let footer = 30.0;
        let height = (ui.available_height() - footer).max(60.0);
        egui::ScrollArea::vertical()
            .id_salt("console_lines")
            .max_height(height)
            .stick_to_bottom(true)
            .auto_shrink(false)
            .show(ui, |ui| {
                if self.console.lines().is_empty() {
                    ui.weak(
                        "Type a command and press Enter. `help` lists the commands; a command goes \
                         to the simulation through the same queue as the player's.",
                    );
                }
                for line in self.console.lines() {
                    ui.monospace(format!("[{}] > {}", line.tick, line.input));
                    match &line.result {
                        Ok(text) if text.is_empty() => {}
                        Ok(text) => {
                            ui.label(text.clone());
                        }
                        Err(why) => {
                            ui.colored_label(ui.visuals().error_fg_color, why.clone());
                        }
                    }
                }
            });

        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .desired_width((ui.available_width() - 70.0).max(80.0))
                    .font(egui::TextStyle::Monospace)
                    .hint_text("command")
                    .lock_focus(true),
            );
            if self.refocus {
                response.request_focus();
                self.refocus = false;
            }
            let (enter, up, down, tab) = ui.input(|input| {
                (
                    input.key_pressed(egui::Key::Enter),
                    input.key_pressed(egui::Key::ArrowUp),
                    input.key_pressed(egui::Key::ArrowDown),
                    input.key_pressed(egui::Key::Tab),
                )
            });
            if response.has_focus() {
                if up {
                    self.recall(true);
                } else if down {
                    self.recall(false);
                } else if tab && let Some(done) = complete(&self.input, &self.console.verbs()) {
                    self.input = done;
                }
            }
            let run = ui.button("Run").clicked();
            if (response.lost_focus() && enter) || run {
                let line = std::mem::take(&mut self.input);
                let console_cx = ConsoleCx {
                    view: cx.view,
                    published: cx.published,
                };
                self.console.execute(&line, &console_cx);
                self.cursor = None;
                self.refocus = true;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_split_on_spaces_and_quotes_hold_them() {
        assert_eq!(tokenize("  a  b ").unwrap(), ["a", "b"]);
        assert_eq!(
            tokenize(r#"say "hello world" 'it''s'"#).unwrap(),
            ["say", "hello world", "its"]
        );
        assert_eq!(
            tokenize(r#"say "a \"b\" \\ c""#).unwrap(),
            ["say", r#"a "b" \ c"#]
        );
        assert_eq!(tokenize(r#"a """#).unwrap(), ["a", ""]);
        assert!(tokenize("").unwrap().is_empty());
    }

    #[test]
    fn an_open_quote_is_an_error() {
        assert!(tokenize(r#"say "oops"#).unwrap_err().contains("not closed"));
        assert!(tokenize("say 'oops").unwrap_err().contains("not closed"));
    }

    fn verbs() -> Vec<ConsoleVerb> {
        ["set_tax", "set_speed", "spawn"]
            .into_iter()
            .map(|name| ConsoleVerb {
                name,
                usage: "",
                summary: "",
            })
            .collect()
    }

    #[test]
    fn completion_of_names_outside_ascii_cuts_between_characters() {
        let verbs: Vec<ConsoleVerb> = ["a\u{e7}", "a\u{f6}", "b\u{e7}ak", "b\u{e7}al"]
            .into_iter()
            .map(|name| ConsoleVerb {
                name,
                usage: "",
                summary: "",
            })
            .collect();
        // The two-byte characters differ in their second byte only.
        assert_eq!(complete("a", &verbs), None);
        assert_eq!(complete("b", &verbs), Some("b\u{e7}a".to_owned()));
    }

    #[test]
    fn completion_extends_to_the_shared_prefix() {
        assert_eq!(complete("s", &verbs()), None);
        assert_eq!(complete("se", &verbs()), Some("set_".to_owned()));
        assert_eq!(complete("set_t", &verbs()), Some("set_tax".to_owned()));
        assert_eq!(complete("set_tax", &verbs()), None);
        assert_eq!(complete("x", &verbs()), None);
        assert_eq!(complete("", &verbs()), None);
        assert_eq!(complete("set_tax 3", &verbs()), None);
    }
}
