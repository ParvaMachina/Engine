//! The content compiler: files to [`ContentDb`].
//!
//! The build is a pure function of the files, the registered kinds and the rule
//! schema (ADR-017). Stages, in order:
//!
//! 1. **scan** the layers through the VFS (paths, links, size ceilings);
//! 2. **parse** every file as JSONC (a layer's `layer.jsonc` manifest first: it
//!    names the layer's namespace);
//! 3. **merge** the layers' operations (`add`, `replace`, `patch`, `remove`;
//!    templates are collected first and applied to the definitions that extend
//!    them);
//! 4. **validate** each merged definition against its kind's schema;
//! 5. **link**: number the definitions, resolve references and aliases, compile
//!    expressions and effect lists with `parva_rules`, check text keys, look for
//!    reference cycles.
//!
//! Every stage collects what it can, so one run lists the problems of a whole
//! pack. Any error means there is no [`ContentDb`]: [`ContentCompiler::build`]
//! returns the diagnostics instead (hot reload keeps the old database on that
//! result). Reference resolution is skipped when stages 1-3 failed, because a
//! definition that never merged would make every reference to it look dangling.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use parva_rules::event::EventSet;
use parva_rules::{Schema, Ty};
use serde_json::{Value, json};

use crate::bundle::ContentBundle;
use crate::cache::{BuildStore, CacheError};
use crate::db::{Compiled, ContentDb, Definition, KindTable, TextKeyRef};
use crate::diag::{Code, Diagnostic, Diagnostics, Location, Severity, SourceMap};
use crate::events::{self, EVENT_KIND, EventKinds, EventLink};
use crate::fingerprint::{Fingerprint, FingerprintHasher, write_json};
use crate::jsonc;
use crate::layer::{self, Conflict};
use crate::limits::Limits;
use crate::namespace::{self, MANIFEST_FILE};
use crate::resolve::{self, DefRef, Edge, KindIds, PostDef, clip};
use crate::schema::{KindRegistry, SchemaError};
use crate::types::visit_chains;
use crate::types::{EffectDef, is_valid_text_key};
use crate::validate::validate;
use crate::vfs::{RawFile, Vfs};
use crate::walk::RefUse;
use crate::walk::{self, ExprMode};

/// A build failed; there is no database.
#[derive(Clone, Debug)]
pub struct ContentError {
    diagnostics: Diagnostics,
}

impl ContentError {
    /// Everything the build found, errors and warnings, sorted by position.
    pub fn diagnostics(&self) -> &Diagnostics {
        &self.diagnostics
    }

    /// Takes the diagnostics.
    pub fn into_diagnostics(self) -> Diagnostics {
        self.diagnostics
    }
}

impl ContentError {
    pub(crate) fn from_diagnostics(diagnostics: Diagnostics) -> ContentError {
        fail(diagnostics)
    }
}

impl fmt::Display for ContentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "content has {} error(s)", self.diagnostics.error_count())?;
        write!(f, "{}", self.diagnostics)
    }
}

impl std::error::Error for ContentError {}

/// A successful build.
#[derive(Debug)]
pub struct Build {
    /// The compiled content.
    pub db: ContentDb,
    /// Non-blocking findings: layer conflicts, an unusable cache entry.
    pub warnings: Diagnostics,
    /// Whether parsing, merging and validation were skipped thanks to the build
    /// cache.
    pub from_cache: bool,
}

/// Says whether a localisation key is defined; see
/// [`ContentCompiler::with_text_key_check`].
pub type TextKeyCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Compiles content for one game: its kinds and its rule schema.
pub struct ContentCompiler {
    kinds: KindRegistry,
    rules: Schema,
    kinds_fingerprint: Fingerprint,
    rules_fingerprint: Fingerprint,
    text_key_check: Option<TextKeyCheck>,
    events: Option<EventKinds>,
}

impl fmt::Debug for ContentCompiler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContentCompiler")
            .field("kinds", &self.kinds)
            .finish_non_exhaustive()
    }
}

impl ContentCompiler {
    /// A compiler for `kinds`, with expressions checked against `rules`.
    ///
    /// # Errors
    ///
    /// Fails if a kind's schema refers to a kind that is not registered.
    pub fn new(kinds: KindRegistry, rules: Schema) -> Result<ContentCompiler, SchemaError> {
        kinds.check_refs()?;
        let kinds_fingerprint = kinds_fingerprint(&kinds);
        let rules_fingerprint = rules_fingerprint(&rules);
        Ok(ContentCompiler {
            kinds,
            rules,
            kinds_fingerprint,
            rules_fingerprint,
            text_key_check: None,
            events: None,
        })
    }

    /// Compiles the events and recurring actions of the content: every
    /// definition of the kinds in `kinds` (registered with
    /// [`EventContent`](crate::EventContent) and
    /// [`RecurringContent`](crate::RecurringContent)) goes through
    /// `parva_rules::event::compile_events`, and the result is
    /// [`ContentDb::events`](crate::ContentDb::events). A problem is a
    /// diagnostic at the field that causes it. The content itself, its
    /// fingerprint and the build cache do not change.
    ///
    /// # Errors
    ///
    /// Fails if a kind is not registered or was registered with another type.
    pub fn with_events(mut self, kinds: EventKinds) -> Result<ContentCompiler, SchemaError> {
        kinds.check(&self.kinds)?;
        self.events = Some(kinds);
        Ok(self)
    }

    /// The name of the kind `trigger_event` effects refer to.
    fn event_kind_name(&self) -> &str {
        self.events
            .as_ref()
            .map_or(EVENT_KIND, |kinds| kinds.event.as_str())
    }

    /// Checks every text key the content uses with `is_defined` (a lookup in the
    /// localisation tables). A key it rejects is a `content.missing_text_key`
    /// *warning* at the field that uses it: translations may lag behind the
    /// content, so the build still succeeds. The check never changes the
    /// content, its fingerprint or the build cache.
    #[must_use]
    pub fn with_text_key_check(
        mut self,
        is_defined: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> ContentCompiler {
        self.text_key_check = Some(Arc::new(is_defined));
        self
    }

    /// The registered kinds.
    pub fn kinds(&self) -> &KindRegistry {
        &self.kinds
    }

    /// The rule schema expressions are compiled against.
    pub fn rules(&self) -> &Schema {
        &self.rules
    }

    /// Builds the content of `vfs`.
    ///
    /// # Errors
    ///
    /// Returns every diagnostic found when there is at least one error.
    pub fn build(&self, vfs: &Vfs) -> Result<Build, ContentError> {
        self.build_with(vfs, None)
    }

    /// Builds the content a [`ContentBundle`] holds (a replay's embedded source,
    /// a crash package). The result is what a build of the original layers gave.
    ///
    /// # Errors
    ///
    /// As [`build`](ContentCompiler::build); a bundle that cannot be turned
    /// back into layers is reported as a `content.io` error.
    pub fn build_bundle(
        &self,
        bundle: &ContentBundle,
        limits: &Limits,
    ) -> Result<Build, ContentError> {
        let vfs = bundle.to_vfs(limits.clone()).map_err(|error| {
            fail({
                let mut diagnostics = Diagnostics::for_limits(limits);
                diagnostics.push(Diagnostic::error(Code::IO, error.to_string()));
                diagnostics
            })
        })?;
        self.build(&vfs)
    }

    /// As [`build`](ContentCompiler::build), reading and writing `store`: when
    /// the sources are unchanged, parsing, merging and validation are skipped.
    ///
    /// # Errors
    ///
    /// As [`build`](ContentCompiler::build). A broken cache is only a warning.
    pub fn build_cached(&self, vfs: &Vfs, store: &dyn BuildStore) -> Result<Build, ContentError> {
        self.build_with(vfs, Some(store))
    }

    fn build_with(&self, vfs: &Vfs, store: Option<&dyn BuildStore>) -> Result<Build, ContentError> {
        let limits = vfs.limits();
        let mut diagnostics = Diagnostics::for_limits(limits);
        let raw = vfs.scan(&mut diagnostics);
        if diagnostics.has_errors() {
            return Err(fail(diagnostics));
        }
        let source_fingerprint = source_fingerprint(vfs, &raw);
        let key = Fingerprint::combine(
            "parva.content.cache.v2",
            &[
                source_fingerprint,
                self.kinds_fingerprint,
                self.rules_fingerprint,
            ],
        );

        let mut cached = None;
        if let Some(store) = store {
            match store.get(&key, limits.max_cache_bytes) {
                Ok(Some(bytes)) => match self.decode_entry(&bytes) {
                    Some(entry) => cached = Some(entry),
                    None => diagnostics.push(Diagnostic::warning(
                        Code::CACHE,
                        format!("cache entry {key} is unusable; rebuilding"),
                    )),
                },
                Ok(None) => {}
                Err(error) => diagnostics.push(Diagnostic::warning(Code::CACHE, error.to_string())),
            }
        }

        let from_cache = cached.is_some();
        let (sources, defs, conflicts, structural_ok) = match cached {
            Some((cached_defs, cached_conflicts)) => {
                // A fresh build reports the conflicts as warnings; so does a
                // cached one, from the conflicts the entry stored.
                for warning in layer::conflict_warnings(&cached_conflicts) {
                    diagnostics.push(warning);
                }
                (SourceMap::new(), cached_defs, cached_conflicts, true)
            }
            None => {
                let mut fresh_sources = SourceMap::new();
                let (fresh_defs, fresh_conflicts, ok) =
                    self.load_fresh(vfs, raw, &mut fresh_sources, &mut diagnostics);
                (fresh_sources, fresh_defs, fresh_conflicts, ok)
            }
        };

        let linked = self.link(&defs, structural_ok, &sources, limits, &mut diagnostics);
        if diagnostics.has_errors() {
            return Err(fail(diagnostics));
        }

        let content_fingerprint = content_fingerprint(&self.kinds, &defs);
        let db = self.assemble(
            defs,
            linked,
            conflicts,
            content_fingerprint,
            source_fingerprint,
            vfs,
        );
        if let (Some(store), false) = (store, from_cache)
            && let Err(CacheError(message)) = store.put(&key, &self.encode_entry(&db))
        {
            diagnostics.push(Diagnostic::warning(Code::CACHE, message));
        }
        diagnostics.sort();
        Ok(Build {
            db,
            warnings: diagnostics,
            from_cache,
        })
    }

    /// Stages 2-4: parse, merge, validate.
    fn load_fresh(
        &self,
        vfs: &Vfs,
        raw: Vec<RawFile>,
        sources: &mut SourceMap,
        diagnostics: &mut Diagnostics,
    ) -> (Vec<PostDef>, Vec<Conflict>, bool) {
        let limits = vfs.limits();
        // Manifests first: a layer's namespace applies to all its files.
        let mut namespaces: Vec<Option<String>> = vec![None; vfs.layer_names().len()];
        let mut claimed = BTreeMap::new();
        for file in &raw {
            if file.path.as_str() == MANIFEST_FILE {
                let name = vfs.display_name(file.layer, &file.path);
                let declared = namespace::read_manifest(
                    file,
                    &name,
                    sources,
                    limits,
                    &mut claimed,
                    diagnostics,
                );
                if let Some(slot) = namespaces.get_mut(file.layer) {
                    *slot = declared;
                }
            }
        }
        let mut operations = Vec::new();
        for file in raw {
            if file.path.as_str() == MANIFEST_FILE {
                continue;
            }
            let name = vfs.display_name(file.layer, &file.path);
            let text = match String::from_utf8(file.bytes) {
                Ok(text) => text,
                Err(_) => {
                    diagnostics.push(Diagnostic::error(
                        Code::ENCODING,
                        format!("{name}: the file is not valid UTF-8"),
                    ));
                    continue;
                }
            };
            let id = sources.add(name, text);
            let parsed = jsonc::parse(sources.text(id).unwrap_or_default(), id, limits);
            match parsed {
                Ok(root) => operations.extend(layer::parse_file(
                    &root,
                    file.layer,
                    namespaces.get(file.layer).and_then(Option::as_deref),
                    &self.kinds,
                    limits,
                    sources,
                    diagnostics,
                )),
                Err(issues) => {
                    for issue in issues {
                        diagnostics.push(
                            Diagnostic::error(issue.code, issue.message)
                                .at(sources.location_at(id, issue.offset)),
                        );
                    }
                }
            }
        }
        let layer_names: Vec<String> = vfs.layer_names().into_iter().map(str::to_string).collect();
        let merged = layer::merge(
            operations,
            &self.kinds,
            &layer_names,
            limits,
            sources,
            diagnostics,
        );
        let structural_ok = !diagnostics.has_errors();

        let mut defs = Vec::with_capacity(merged.defs.len());
        for def in merged.defs {
            let Some(kind) = self.kinds.kind(def.kind) else {
                continue;
            };
            let data = def.data.to_json();
            let mut label = format!("{}/{}", kind.name, def.id);
            if let Some((template, span)) = &def.template {
                label = format!(
                    "{label} (extends template `{template}`, defined at {})",
                    sources
                        .location(*span)
                        .map_or_else(|| "?".to_string(), |at| at.to_string())
                );
            }
            // Ceilings on the trees the rule engine reads come before the schema,
            // whose error reporting of a huge wrong tree costs more than its size.
            let oversize = if def.broken {
                Vec::new()
            } else {
                walk::oversize(&kind.schema, &data, limits)
            };
            for tree in &oversize {
                diagnostics.push_lazy(Severity::Error, || {
                    Diagnostic::error(Code::LIMIT, format!("{label}: {}", tree.message))
                        .at(sources.location(def.data.nearest(&tree.pointer).span))
                        .with_help("split it into several definitions or events, or shorten it")
                });
            }
            let valid = !def.broken
                && oversize.is_empty()
                && validate(kind, &def.data, &data, &label, sources, diagnostics);
            defs.push(PostDef {
                kind: def.kind,
                id_location: sources.location(def.id_span),
                aliases: def
                    .aliases
                    .iter()
                    .map(|(alias, span)| (alias.clone(), sources.location(*span)))
                    .collect(),
                id: def.id,
                data,
                node: Some(def.data),
                valid,
            });
        }
        (defs, merged.conflicts, structural_ok)
    }

    /// Stage 5.
    fn link(
        &self,
        defs: &[PostDef],
        structural_ok: bool,
        sources: &SourceMap,
        limits: &Limits,
        diagnostics: &mut Diagnostics,
    ) -> Linked {
        let (ids, _) = resolve::build_ids(defs, &self.kinds, diagnostics);
        let mut positions: Vec<Vec<usize>> = vec![Vec::new(); self.kinds.len()];
        for (position, def) in defs.iter().enumerate() {
            positions[def.kind].push(position);
        }
        let mut linked = Linked {
            ids,
            refs: vec![BTreeMap::new(); defs.len()],
            programs: vec![BTreeMap::new(); defs.len()],
            text_keys: Vec::new(),
            events: None,
        };
        let mut edges = Vec::new();
        let mut annotation_budget = limits.max_annotation_bytes;
        for (position, def) in defs.iter().enumerate() {
            if !def.valid {
                continue;
            }
            let Some(kind) = self.kinds.kind(def.kind) else {
                continue;
            };
            let (annotations, complete) =
                walk::collect(&kind.schema, &def.data, &mut annotation_budget);
            if !complete {
                diagnostics.push(
                    Diagnostic::error(
                        Code::LIMIT,
                        format!(
                            "{}: the references, expressions and keys of this pack take more than {} bytes",
                            def.label(&self.kinds),
                            limits.max_annotation_bytes
                        ),
                    )
                    .at(def.locate(sources, ""))
                    .with_help("split the content into smaller definitions"),
                );
                break;
            }
            if structural_ok {
                for reference in &annotations.refs {
                    let Some(target) = resolve::resolve_ref(
                        reference,
                        def,
                        &self.kinds,
                        &linked.ids,
                        sources,
                        diagnostics,
                    ) else {
                        continue;
                    };
                    linked.refs[position].insert(reference.pointer.clone(), target);
                    if reference.acyclic
                        && let Some(&to) = positions
                            .get(target.kind)
                            .and_then(|list| list.get(target.index as usize))
                    {
                        edges.push(Edge {
                            from: position,
                            to,
                            pointer: reference.pointer.clone(),
                        });
                    }
                }
            }
            for expression in &annotations.exprs {
                if let Some(program) =
                    self.compile_expression(expression, def, sources, diagnostics)
                {
                    linked.programs[position]
                        .insert(expression.pointer.clone(), Compiled::Expr(program));
                }
            }
            for effects in &annotations.effects {
                if let Some(program) = self.compile_effect_list(
                    effects,
                    def,
                    &linked.ids,
                    structural_ok,
                    &mut linked.refs[position],
                    sources,
                    diagnostics,
                ) {
                    linked.programs[position]
                        .insert(effects.pointer.clone(), Compiled::Effects(program));
                }
            }
            for text in &annotations.text_keys {
                if is_valid_text_key(&text.key) {
                    if let Some(check) = &self.text_key_check
                        && !check(&text.key)
                    {
                        diagnostics.push_lazy(Severity::Warning, || {
                            Diagnostic::warning(
                                Code::MISSING_TEXT_KEY,
                                format!(
                                    "{}: the text key `{}` is not defined",
                                    def.label(&self.kinds),
                                    clip(&text.key)
                                ),
                            )
                            .at(def.locate(sources, &text.pointer))
                            .with_help("add it to the localisation tables of the base locale")
                        });
                    }
                    linked.text_keys.push(TextKeyRef {
                        kind: kind.name.clone(),
                        id: def.id.clone(),
                        pointer: text.pointer.clone(),
                        key: text.key.clone(),
                    });
                } else {
                    diagnostics.push_lazy(Severity::Error, || {
                        Diagnostic::error(
                            Code::TEXT_KEY,
                            format!(
                                "{}: `{}` is not a valid text key",
                                def.label(&self.kinds),
                                clip(&text.key)
                            ),
                        )
                        .at(def.locate(sources, &text.pointer))
                        .with_help("keys are dot-separated segments of lowercase letters, digits and `_`, like `event.famine.title`")
                    });
                }
            }
        }
        resolve::find_cycles(defs, &edges, &self.kinds, sources, diagnostics);
        linked.text_keys.sort();
        linked.text_keys.dedup();
        if let Some(names) = &self.events
            && structural_ok
            && !diagnostics.has_errors()
        {
            linked.events = events::build(
                &EventLink {
                    kinds: &self.kinds,
                    rules: &self.rules,
                    names,
                    defs,
                    positions: &positions,
                    ids: &linked.ids,
                    refs: &linked.refs,
                    sources,
                },
                diagnostics,
            );
        }
        linked
    }

    fn compile_expression(
        &self,
        expression: &walk::ExprUse,
        def: &PostDef,
        sources: &SourceMap,
        diagnostics: &mut Diagnostics,
    ) -> Option<parva_rules::Program> {
        let result = match expression.mode {
            ExprMode::Condition => parva_rules::compile_condition(&expression.source, &self.rules),
            ExprMode::Number => parva_rules::compile_as(&expression.source, &self.rules, Ty::Fx),
            ExprMode::Any => parva_rules::compile(&expression.source, &self.rules),
        };
        match result {
            Ok(program) => Some(program),
            Err(error) => {
                diagnostics.push_lazy(Severity::Error, || {
                    self.expression_error(
                        def,
                        sources,
                        &expression.pointer,
                        &expression.source,
                        &error,
                    )
                });
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_effect_list(
        &self,
        effects: &walk::EffectsUse,
        def: &PostDef,
        ids: &[KindIds],
        resolve_chains: bool,
        refs: &mut BTreeMap<String, DefRef>,
        sources: &SourceMap,
        diagnostics: &mut Diagnostics,
    ) -> Option<parva_rules::EffectProgram> {
        let mut list: Vec<EffectDef> = match serde_json::from_value(effects.value.clone()) {
            Ok(list) => list,
            Err(error) => {
                diagnostics.push(
                    Diagnostic::error(
                        Code::EFFECTS,
                        format!("{}: malformed effect list: {error}", def.label(&self.kinds)),
                    )
                    .at(def.locate(sources, &effects.pointer)),
                );
                return None;
            }
        };
        if resolve_chains {
            self.resolve_chains(&mut list, effects, def, ids, refs, sources, diagnostics);
        }
        let specs: Vec<_> = list.iter().map(EffectDef::to_spec).collect();
        match parva_rules::compile_effects(&specs, &self.rules) {
            Ok(program) => Some(program),
            Err(failure) => {
                diagnostics.push_lazy(Severity::Error, || {
                    let pointer = format!(
                        "{}{}",
                        effects.pointer,
                        effect_location_to_pointer(&failure.location)
                    );
                    let source = def
                        .data
                        .pointer(&pointer)
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    self.expression_error(def, sources, &pointer, source, &failure.error)
                });
                None
            }
        }
    }

    /// Resolves the event ids of the `trigger_event` effects of `list` like
    /// references (namespace rule included) and rewrites them to the canonical
    /// ids, so the compiled program names the event definition itself.
    #[allow(clippy::too_many_arguments)]
    fn resolve_chains(
        &self,
        list: &mut [EffectDef],
        effects: &walk::EffectsUse,
        def: &PostDef,
        ids: &[KindIds],
        refs: &mut BTreeMap<String, DefRef>,
        sources: &SourceMap,
        diagnostics: &mut Diagnostics,
    ) {
        let kind = self.event_kind_name();
        // Without `with_events` the kind of that name is the game's own, whatever
        // shape it has: a chain into it would compile and then never run.
        let registered = self.events.is_some() && self.kinds.index_of(kind).is_some();
        visit_chains(list, &effects.pointer, &mut |pointer, id| {
            if !registered {
                diagnostics.push_lazy(Severity::Error, || {
                    Diagnostic::error(
                        Code::UNKNOWN_KIND,
                        format!(
                            "{}: `trigger_event` starts an event, but the game did not ask for the engine's events (kind `{kind}`)",
                            def.label(&self.kinds)
                        ),
                    )
                    .at(def.locate(sources, pointer))
                    .with_help(format!(
                        "register the kind `{kind}` with `EventContent` and call `ContentCompiler::with_events`"
                    ))
                });
                return;
            }
            let reference = RefUse {
                pointer: pointer.to_string(),
                kind: kind.to_string(),
                acyclic: false,
                id: id.clone(),
            };
            if let Some(target) =
                resolve::resolve_ref(&reference, def, &self.kinds, ids, sources, diagnostics)
            {
                refs.insert(pointer.to_string(), target);
                if let Some(canonical) = ids
                    .get(target.kind)
                    .and_then(|table| table.ids.get(target.index as usize))
                {
                    id.clone_from(canonical);
                }
            }
        });
    }

    fn expression_error(
        &self,
        def: &PostDef,
        sources: &SourceMap,
        pointer: &str,
        source: &str,
        error: &parva_rules::Error,
    ) -> Diagnostic {
        expression_diagnostic(&self.kinds, def, sources, pointer, source, error)
    }

    fn assemble(
        &self,
        defs: Vec<PostDef>,
        linked: Linked,
        conflicts: Vec<Conflict>,
        fingerprint: Fingerprint,
        source_fingerprint: Fingerprint,
        vfs: &Vfs,
    ) -> ContentDb {
        let Linked {
            ids,
            refs,
            programs,
            text_keys,
            events,
        } = linked;
        let mut tables: Vec<KindTable> = self
            .kinds
            .names()
            .zip(ids)
            .map(|(name, ids)| KindTable {
                name: name.to_string(),
                defs: Vec::with_capacity(ids.ids.len()),
                lookup: ids.lookup,
            })
            .collect();
        for ((def, refs), programs) in defs.into_iter().zip(refs).zip(programs) {
            if let Some(table) = tables.get_mut(def.kind) {
                table.defs.push(Definition {
                    id: def.id,
                    aliases: def.aliases.into_iter().map(|(alias, _)| alias).collect(),
                    data: def.data,
                    origin: def.id_location,
                    refs,
                    programs,
                });
            }
        }
        ContentDb {
            kinds: tables,
            fingerprint,
            source_fingerprint,
            layers: vfs.layer_names().into_iter().map(str::to_string).collect(),
            conflicts,
            text_keys,
            events,
        }
    }

    fn encode_entry(&self, db: &ContentDb) -> Vec<u8> {
        let mut defs = Vec::new();
        for table in &db.kinds {
            for def in &table.defs {
                defs.push(json!({
                    "kind": table.name,
                    "id": def.id,
                    "aliases": def.aliases,
                    "origin": def.origin,
                    "data": def.data,
                }));
            }
        }
        let entry = json!({
            "format": 1,
            "fingerprint": db.fingerprint.to_hex(),
            "defs": defs,
            "conflicts": db.conflicts,
        });
        entry.to_string().into_bytes()
    }

    /// Reads a cache entry back; `None` if anything about it is off.
    fn decode_entry(&self, bytes: &[u8]) -> Option<(Vec<PostDef>, Vec<Conflict>)> {
        let entry: Value = serde_json::from_slice(bytes).ok()?;
        if entry.get("format")?.as_u64()? != 1 {
            return None;
        }
        let stored = Fingerprint::from_hex(entry.get("fingerprint")?.as_str()?)?;
        let mut defs = Vec::new();
        for item in entry.get("defs")?.as_array()? {
            let kind = self.kinds.index_of(item.get("kind")?.as_str()?)?;
            let origin: Option<Location> =
                serde_json::from_value(item.get("origin")?.clone()).ok()?;
            let aliases = item
                .get("aliases")?
                .as_array()?
                .iter()
                .map(|alias| Some((alias.as_str()?.to_string(), origin.clone())))
                .collect::<Option<Vec<_>>>()?;
            defs.push(PostDef {
                kind,
                id: item.get("id")?.as_str()?.to_string(),
                id_location: origin,
                aliases,
                data: item.get("data")?.clone(),
                node: None,
                valid: true,
            });
        }
        if content_fingerprint(&self.kinds, &defs) != stored {
            return None;
        }
        let conflicts = serde_json::from_value(entry.get("conflicts")?.clone()).ok()?;
        Some((defs, conflicts))
    }
}

/// The diagnostic of a rule-language error inside the expression at `pointer`
/// of `def`, positioned at the offending character of the literal when it can
/// be (the literal has no escapes), else at the field.
pub(crate) fn expression_diagnostic(
    kinds: &KindRegistry,
    def: &PostDef,
    sources: &SourceMap,
    pointer: &str,
    source: &str,
    error: &parva_rules::Error,
) -> Diagnostic {
    let location = def.node.as_ref().and_then(|root| {
        let node = root.nearest(pointer);
        let literal = sources.slice(node.span);
        match (node.as_str(), literal) {
            // Without escapes the expression text is the literal's text, so a
            // byte offset inside the expression maps straight into the file.
            (Some(_), Some(literal)) if !literal.contains('\\') && !source.is_empty() => {
                let offset = (node.span.start as usize + 1 + error.span.start)
                    .min(node.span.end.saturating_sub(1) as usize);
                sources.location_at(node.span.file, offset)
            }
            _ => sources.location(node.span),
        }
    });
    Diagnostic::error(
        Code::from_rules(error.kind),
        format!("{}: {}", def.label(kinds), error.message),
    )
    .at(location.or_else(|| def.locate(sources, pointer)))
    .with_help(format!("in the expression `{}`", clip(source)))
}

fn fail(mut diagnostics: Diagnostics) -> ContentError {
    diagnostics.sort();
    ContentError { diagnostics }
}

struct Linked {
    ids: Vec<KindIds>,
    refs: Vec<BTreeMap<String, DefRef>>,
    programs: Vec<BTreeMap<String, Compiled>>,
    text_keys: Vec<TextKeyRef>,
    events: Option<EventSet>,
}

/// `[1].then[0].value` to `/1/then/0/value`.
pub(crate) fn effect_location_to_pointer(location: &str) -> String {
    let mut pointer = String::new();
    let mut chars = location.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' => {
                pointer.push('/');
                for digit in chars.by_ref() {
                    if digit == ']' {
                        break;
                    }
                    pointer.push(digit);
                }
            }
            '.' => pointer.push('/'),
            other => pointer.push(other),
        }
    }
    pointer
}

fn source_fingerprint(vfs: &Vfs, files: &[RawFile]) -> Fingerprint {
    let entries: Vec<(usize, &str, &[u8])> = files
        .iter()
        .map(|file| (file.layer, file.path.as_str(), file.bytes.as_slice()))
        .collect();
    source_fingerprint_of(&vfs.layer_names(), &entries)
}

/// The source fingerprint of layers `names` holding `files` (layer index, path,
/// bytes) in scan order. A [`ContentBundle`] computes the same value as the
/// build of the layers it was taken from.
pub(crate) fn source_fingerprint_of(names: &[&str], files: &[(usize, &str, &[u8])]) -> Fingerprint {
    let mut hasher = FingerprintHasher::new("parva.content.source.v1");
    hasher.writer().write_len(names.len());
    for name in names {
        hasher.writer().write_str(name);
    }
    hasher.writer().write_len(files.len());
    for (layer, path, bytes) in files {
        hasher.writer().write_len(*layer);
        hasher.writer().write_str(path);
        hasher.writer().write_bytes_prefixed(bytes);
    }
    hasher.finish()
}

fn kinds_fingerprint(kinds: &KindRegistry) -> Fingerprint {
    let mut hasher = FingerprintHasher::new("parva.content.kinds.v1");
    hasher.writer().write_len(kinds.len());
    for name in kinds.names() {
        hasher.writer().write_str(name);
        if let Some(schema) = kinds.schema_of(name) {
            write_json(hasher.writer(), schema);
        }
    }
    hasher.finish()
}

fn rules_fingerprint(schema: &Schema) -> Fingerprint {
    let mut hasher = FingerprintHasher::new("parva.content.rules.v1");
    let mut index = 0u16;
    while let Some(table) = schema.table(index) {
        let writer = hasher.writer();
        writer.write_str(table.name);
        writer.write_len(table.columns.len());
        for column in table.columns {
            writer.write_str(column.name);
            writer.write_str(column.ty);
            writer.write_str(column.relation.unwrap_or(""));
            writer.write_bool(column.canonical);
            writer.write_bool(column.derived);
        }
        index += 1;
    }
    let mut scope = 0usize;
    while let (Some(name), Some(table)) = (schema.scope_name(scope), schema.scope_table(scope)) {
        hasher.writer().write_str(name);
        hasher.writer().write_u16(table);
        scope += 1;
    }
    hasher.finish()
}

/// The content fingerprint: kinds in registration order, definitions of a kind
/// in index order, each with id, sorted aliases and canonical data.
fn content_fingerprint(kinds: &KindRegistry, defs: &[PostDef]) -> Fingerprint {
    let mut hasher = FingerprintHasher::new("parva.content.db.v1");
    hasher.writer().write_len(kinds.len());
    for (index, name) in kinds.names().enumerate() {
        let members: Vec<&PostDef> = defs.iter().filter(|def| def.kind == index).collect();
        hasher.writer().write_str(name);
        hasher.writer().write_len(members.len());
        for def in members {
            hasher.writer().write_str(&def.id);
            let mut aliases: Vec<&str> = def
                .aliases
                .iter()
                .map(|(alias, _)| alias.as_str())
                .collect();
            aliases.sort_unstable();
            hasher.writer().write_len(aliases.len());
            for alias in aliases {
                hasher.writer().write_str(alias);
            }
            write_json(hasher.writer(), &def.data);
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_locations_become_pointers() {
        assert_eq!(
            effect_location_to_pointer("[1].then[0].value"),
            "/1/then/0/value"
        );
        assert_eq!(effect_location_to_pointer("[0]"), "/0");
        assert_eq!(effect_location_to_pointer(""), "");
    }
}
