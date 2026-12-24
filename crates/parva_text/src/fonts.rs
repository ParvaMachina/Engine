//! Font discovery and registration (system fonts through fontique, plus fonts the game ships).

use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
use parley::{FontContext, FontFamily, FontFamilyName, GenericFamily, LayoutContext};

use crate::TextError;
use crate::layout::SpanBrush;

/// Which font family text is set in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FamilyChoice {
    /// The platform's UI font (San Francisco, Segoe UI, ...).
    SystemUi,
    /// A generic sans-serif face.
    SansSerif,
    /// A generic serif face.
    Serif,
    /// A generic monospace face.
    Monospace,
    /// A family by name, from the system or registered with [`FontSystem::register_font`].
    Named(String),
}

impl FamilyChoice {
    pub(crate) fn to_parley(&self) -> FontFamily<'_> {
        match self {
            FamilyChoice::SystemUi => FontFamilyName::Generic(GenericFamily::SystemUi).into(),
            FamilyChoice::SansSerif => FontFamilyName::Generic(GenericFamily::SansSerif).into(),
            FamilyChoice::Serif => FontFamilyName::Generic(GenericFamily::Serif).into(),
            FamilyChoice::Monospace => FontFamilyName::Generic(GenericFamily::Monospace).into(),
            FamilyChoice::Named(name) => FontFamily::named(name),
        }
    }
}

/// The font database and the scratch space shaping needs.
///
/// System fonts are discovered by the first call that needs them (`family_names`, `shape`).
/// Fallback to other families for characters the chosen font lacks is whatever fontique does
/// by default; an explicit fallback chain is M6 work.
pub struct FontSystem {
    pub(crate) fonts: FontContext,
    pub(crate) layouts: LayoutContext<SpanBrush>,
}

impl Default for FontSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl FontSystem {
    /// A font system that sees the system fonts.
    pub fn new() -> Self {
        Self {
            fonts: FontContext::new(),
            layouts: LayoutContext::new(),
        }
    }

    /// A font system that finds no system fonts: only fonts passed to
    /// [`FontSystem::register_font`] exist. Shaping then does not depend on what the machine has
    /// installed, which is what visual regression tests and packaged games want.
    ///
    /// The generic families ([`FamilyChoice::SystemUi`] and friends) resolve to nothing here, so
    /// text must name a registered family ([`FamilyChoice::Named`]); characters the registered
    /// fonts lack have no fallback and show up in
    /// [`ShapedText::missing_glyph_count`](crate::ShapedText::missing_glyph_count).
    pub fn without_system_fonts() -> Self {
        let collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: false,
        });
        Self {
            fonts: FontContext {
                collection,
                source_cache: SourceCache::default(),
            },
            layouts: LayoutContext::new(),
        }
    }

    /// Registers font data (TTF, OTF or a collection) and returns the names of the families it
    /// added to. Registered fonts win over system fonts of the same family.
    pub fn register_font(&mut self, data: Vec<u8>) -> Result<Vec<String>, TextError> {
        let registered = self.fonts.collection.register_fonts(Blob::from(data), None);
        if registered.is_empty() {
            return Err(TextError::Font("no usable font in the data".to_owned()));
        }
        let mut names = Vec::new();
        for (id, _) in registered {
            if let Some(name) = self.fonts.collection.family_name(id) {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    /// Names of every available family, system and registered.
    pub fn family_names(&mut self) -> Vec<String> {
        self.fonts
            .collection
            .family_names()
            .map(str::to_owned)
            .collect()
    }

    /// Number of available families.
    pub fn family_count(&mut self) -> usize {
        self.fonts.collection.family_names().count()
    }

    /// Whether a family with this exact name exists.
    pub fn has_family(&mut self, name: &str) -> bool {
        self.fonts.collection.family_id(name).is_some()
    }
}
