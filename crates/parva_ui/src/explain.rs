//! Tooltip content and the display of explanations.
//!
//! [`TooltipContent`] is plain data: a title, a body and lines, any of which can carry nested
//! content that opens as the next tooltip level. [`DenialView`] mirrors the simulation's
//! `Denial` (a localisation key, parameters and a tree of causes) without depending on it: the
//! application maps one to the other, so this crate keeps to the presentation layer.
//! [`DenialView::to_tooltip`] turns the tree into nested tooltip content.

use std::sync::Arc;

/// Deepest tooltip nesting. Causes below this depth are shown inline in the deepest level.
pub const MAX_TOOLTIP_DEPTH: usize = 3;

/// One line of a tooltip.
#[derive(Clone, Debug, PartialEq)]
pub struct TooltipLine {
    /// The text.
    pub text: String,
    /// Indentation steps (used for causes shown inline).
    pub indent: u8,
    /// Content that opens as the next tooltip level while the pointer rests on this line.
    pub nested: Option<Arc<TooltipContent>>,
}

impl TooltipLine {
    /// A plain line.
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            indent: 0,
            nested: None,
        }
    }

    /// A line that opens `content` as the next level.
    pub fn nested(text: impl Into<String>, content: TooltipContent) -> Self {
        Self {
            text: text.into(),
            indent: 0,
            nested: Some(Arc::new(content)),
        }
    }
}

/// What one tooltip level shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TooltipContent {
    /// Heading.
    pub title: String,
    /// Paragraph under the heading.
    pub body: Option<String>,
    /// Further lines.
    pub lines: Vec<TooltipLine>,
    /// The title, the body and the lines are translation markup (`[b]`, `[c=bad]`, `[icon=gold]`,
    /// `[link=concept.x]`) and not plain text. A link opens the concept as the next level.
    pub markup: bool,
}

impl TooltipContent {
    /// Content with a title only.
    pub fn titled(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    /// The same content, its texts read as translation markup.
    #[must_use]
    pub fn with_markup(mut self) -> Self {
        self.markup = true;
        self
    }

    /// The same content with a body paragraph.
    #[must_use]
    pub fn with_body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// The same content with one more line.
    #[must_use]
    pub fn with_line(mut self, line: TooltipLine) -> Self {
        self.lines.push(line);
        self
    }

    /// How many tooltip levels this content opens when every nested line is followed.
    pub fn depth(&self) -> usize {
        1 + self
            .lines
            .iter()
            .filter_map(|line| line.nested.as_deref())
            .map(TooltipContent::depth)
            .max()
            .unwrap_or(0)
    }
}

/// Turns a localisation key and its parameters into text. The application plugs the real
/// localiser in; [`KeyLocalizer`] is the fallback.
pub trait Localizer {
    /// The message for `key` with `params` filled in.
    fn message(&self, key: &str, params: &[(String, String)]) -> String;
}

/// Shows the key and its parameters verbatim: `key (name = value, ...)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyLocalizer;

impl Localizer for KeyLocalizer {
    fn message(&self, key: &str, params: &[(String, String)]) -> String {
        if params.is_empty() {
            return key.to_owned();
        }
        let list: Vec<String> = params
            .iter()
            .map(|(name, value)| format!("{name} = {value}"))
            .collect();
        format!("{key} ({})", list.join(", "))
    }
}

/// A refusal and its causes, as the UI shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DenialView {
    /// Localisation key of the reason.
    pub key: String,
    /// Parameters of the message, already formatted.
    pub params: Vec<(String, String)>,
    /// Sub-reasons.
    pub causes: Vec<DenialView>,
}

impl DenialView {
    /// A denial without parameters or causes.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            params: Vec::new(),
            causes: Vec::new(),
        }
    }

    /// The same denial with one more parameter.
    #[must_use]
    pub fn with_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.params.push((name.into(), value.into()));
        self
    }

    /// The same denial with one more cause.
    #[must_use]
    pub fn with_cause(mut self, cause: DenialView) -> Self {
        self.causes.push(cause);
        self
    }

    /// The localised message of this node alone.
    pub fn message(&self, localizer: &dyn Localizer) -> String {
        localizer.message(&self.key, &self.params)
    }

    /// Tooltip content: `title` as the heading, this reason as the body, every cause as a line.
    /// A cause with causes of its own opens them as the next level, down to
    /// [`MAX_TOOLTIP_DEPTH`] levels; deeper causes are listed inline, indented.
    pub fn to_tooltip(&self, title: &str, localizer: &dyn Localizer) -> TooltipContent {
        self.level(title, localizer, MAX_TOOLTIP_DEPTH)
    }

    fn level(&self, title: &str, localizer: &dyn Localizer, levels_left: usize) -> TooltipContent {
        let mut content = TooltipContent::titled(title).with_body(self.message(localizer));
        for cause in &self.causes {
            if cause.causes.is_empty() {
                content
                    .lines
                    .push(TooltipLine::plain(cause.message(localizer)));
            } else if levels_left > 1 {
                let nested = cause.level(title, localizer, levels_left - 1);
                content
                    .lines
                    .push(TooltipLine::nested(cause.message(localizer), nested));
            } else {
                cause.flatten_into(&mut content.lines, localizer, 0);
            }
        }
        content
    }

    fn flatten_into(&self, lines: &mut Vec<TooltipLine>, localizer: &dyn Localizer, indent: u8) {
        lines.push(TooltipLine {
            text: self.message(localizer),
            indent,
            nested: None,
        });
        for cause in &self.causes {
            cause.flatten_into(lines, localizer, indent.saturating_add(1));
        }
    }
}
