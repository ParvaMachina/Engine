//! The names on the map: which countries hold what, their names in the language shown, and the
//! label axes of their territories.
//!
//! The axes ([`parva_map::region_axes`]) are computed on a thread of their own, only for the
//! countries whose territory changed. Until the answer is there the country keeps the label it
//! had. Where and how the names are drawn is [`parva_map_render::MapLabels`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use parva_content::ContentDb;
use parva_l10n::Localization;
use parva_map::{BakedMap, ProvinceId, ProvinceKind, RegionAxis, region_axes};
use parva_map_render::{Camera, MapLabelStyle, MapLabels, MapRenderer, Viewport};
use parva_sim::Snapshot;
use parva_text::{FamilyChoice, TextSystem};

use super::map_modes::owner_key;
use super::numbers::{province_title, sentence};
use super::{UI_FONT_FAMILY, strings};
use crate::sim::tables::{CountryId, CountryTable, ProvinceTable};

/// The label styles of the sandbox: the engine's, in the font of the panels.
fn style() -> MapLabelStyle {
    let family = FamilyChoice::Named(UI_FONT_FAMILY.to_owned());
    let mut style = MapLabelStyle::default();
    style.province.text.family = family.clone();
    style.country.text.family = family;
    style
}

/// The name of a province as the map shows it. The panels add the tag of the country a province
/// is named after to tell equal names apart; on the map, where the colour says who holds it,
/// the tag would mislead after a conquest.
fn map_name(l10n: &Localization, key: &str) -> String {
    let name = strings::province_name(l10n, key);
    match key.split_once('_') {
        Some((_, rest)) if name == province_title(key) => sentence(rest),
        _ => name,
    }
}

/// A territory whose axes are wanted.
struct Job {
    owner: u32,
    request: u64,
    provinces: Vec<ProvinceId>,
}

/// The axes of a territory.
struct Done {
    owner: u32,
    request: u64,
    /// The provinces the axes are of.
    provinces: Vec<ProvinceId>,
    axes: Vec<RegionAxis>,
}

/// The thread that computes axes. It ends when this is dropped.
struct AxisThread {
    jobs: Sender<Job>,
    done: Receiver<Done>,
}

impl AxisThread {
    fn spawn(map: Arc<BakedMap>) -> AxisThread {
        let (jobs, wanted) = channel::<Job>();
        let (answer, done) = channel();
        let work = move || {
            while let Ok(job) = wanted.recv() {
                // Of several requests for a country only the newest matters.
                let mut batch = BTreeMap::from([(job.owner, job)]);
                batch.extend(wanted.try_iter().map(|job| (job.owner, job)));
                for job in batch.into_values() {
                    let axes = region_axes(&map, &job.provinces).unwrap_or_else(|error| {
                        tracing::warn!(%error, "a country cannot be labelled");
                        Vec::new()
                    });
                    let done = Done {
                        owner: job.owner,
                        request: job.request,
                        provinces: job.provinces,
                        axes,
                    };
                    if answer.send(done).is_err() {
                        return;
                    }
                }
            }
        };
        if let Err(error) = std::thread::Builder::new()
            .name("map-labels".to_owned())
            .spawn(work)
        {
            tracing::warn!(%error, "countries cannot be labelled");
        }
        AxisThread { jobs, done }
    }
}

#[derive(Debug)]
struct Territory {
    country: CountryId,
    provinces: Vec<ProvinceId>,
    /// The newest request and the newest one answered.
    asked: u64,
    answered: u64,
}

/// What a label frame was laid out for.
type View = (Camera, (u32, u32), u32, u64);

/// The client's side of the map labels.
pub struct ClientLabels {
    map: Arc<BakedMap>,
    labels: MapLabels,
    thread: AxisThread,
    /// By owner key.
    territories: BTreeMap<u32, Territory>,
    requests: u64,
    /// The version of the owner column the territories were read at.
    owners: Option<u64>,
    /// The version of the translations and the content the names are from.
    named: Option<(u64, Arc<ContentDb>)>,
    laid_out: Option<View>,
}

impl ClientLabels {
    /// Labels for `map`; nothing is named before the first [`ClientLabels::refresh`].
    pub fn new(map: &Arc<BakedMap>) -> ClientLabels {
        ClientLabels {
            map: Arc::clone(map),
            labels: MapLabels::new(map, style()),
            thread: AxisThread::spawn(Arc::clone(map)),
            territories: BTreeMap::new(),
            requests: 0,
            owners: None,
            named: None,
            laid_out: None,
        }
    }

    /// Brings the names and the territories up to date with `snapshot`, and asks for the axes
    /// of every country whose territory changed. Returns how many were asked for.
    pub fn refresh(
        &mut self,
        snapshot: &Snapshot,
        map: &BakedMap,
        l10n: &Localization,
        db: &Arc<ContentDb>,
    ) -> usize {
        // The version changes with the language and with translations read again.
        let renamed = self
            .named
            .as_ref()
            .is_none_or(|(shown, content)| *shown != l10n.version() || !Arc::ptr_eq(content, db));
        if renamed {
            for province in map.graph().provinces() {
                if province.kind == ProvinceKind::Land {
                    let name = map_name(l10n, &province.key);
                    self.labels.set_province_text(map, province.id, Some(name));
                }
            }
            self.named = Some((l10n.version(), Arc::clone(db)));
        }
        let Some(provinces) = snapshot.table::<ProvinceTable>() else {
            return 0;
        };
        let owners = provinces.owner_column();
        let version = owners.root_hash();
        let moved = self.owners != Some(version);
        let asked = if moved {
            self.owners = Some(version);
            self.assign(map, |row| owners.get(row).copied())
        } else {
            0
        };
        if (moved || renamed)
            && let Some(countries) = snapshot.table::<CountryTable>()
        {
            for (key, territory) in &self.territories {
                let tag = countries.get_tag(territory.country).unwrap_or_default();
                let name = strings::country_name(l10n, db, tag);
                self.labels.set_country_name(*key, &name);
            }
        }
        asked
    }

    /// Gives every province the owner `owner_of` says for its row of the graph, drops the
    /// countries left without one, and asks for the axes of those whose territory changed.
    /// Returns how many were asked for.
    fn assign(&mut self, map: &BakedMap, owner_of: impl Fn(usize) -> Option<CountryId>) -> usize {
        // The rows of the province table are in the order of the graph.
        let mut now: BTreeMap<u32, (CountryId, Vec<ProvinceId>)> = BTreeMap::new();
        for (row, province) in map.graph().provinces().iter().enumerate() {
            let Some(owner) = owner_of(row) else {
                continue;
            };
            if !owner.is_none() {
                now.entry(owner_key(owner))
                    .or_insert_with(|| (owner, Vec::new()))
                    .1
                    .push(province.id);
            }
        }
        let labels = &mut self.labels;
        self.territories.retain(|key, _| {
            let held = now.contains_key(key);
            if !held {
                labels.remove_country(*key);
            }
            held
        });
        let mut asked = 0;
        for (key, (country, provinces)) in now {
            // An answer to anything asked before a country was here is not about it.
            let territory = self.territories.entry(key).or_insert(Territory {
                country,
                provinces: Vec::new(),
                asked: self.requests,
                answered: self.requests,
            });
            territory.country = country;
            if territory.provinces == provinces {
                continue;
            }
            self.requests += 1;
            asked += 1;
            territory.asked = self.requests;
            territory.provinces.clone_from(&provinces);
            // A thread that is gone has said so already.
            let _ = self.thread.jobs.send(Job {
                owner: key,
                request: self.requests,
                provinces,
            });
        }
        asked
    }

    fn take(&mut self, done: Done) {
        if let Some(territory) = self.territories.get_mut(&done.owner)
            && done.request > territory.answered
        {
            territory.answered = done.request;
            self.labels
                .set_country_territory(&self.map, done.owner, &done.provinces, &done.axes);
        }
    }

    /// Takes the axes that have arrived.
    pub fn poll(&mut self) {
        while let Ok(done) = self.thread.done.try_recv() {
            self.take(done);
        }
    }

    /// Waits for every axis that was asked for: a run without a window whose pictures must not
    /// depend on how fast the thread is.
    pub fn wait(&mut self) {
        while self.territories.values().any(|t| t.answered != t.asked) {
            let Ok(done) = self.thread.done.recv() else {
                return;
            };
            self.take(done);
        }
    }

    /// Hands `renderer` the labels of this view, when the view or a name changed.
    pub fn show(
        &mut self,
        renderer: &mut MapRenderer,
        text: &mut TextSystem,
        camera: Camera,
        viewport: (u32, u32),
        dpi: f32,
    ) {
        let view = (camera, viewport, dpi.to_bits(), self.labels.revision());
        if self.laid_out == Some(view) {
            return;
        }
        let frame = self.labels.layout(
            renderer.map(),
            text,
            &camera,
            Viewport::new(viewport.0, viewport.1),
            dpi,
        );
        renderer.set_labels(Some(frame));
        self.laid_out = Some(view);
    }
}

#[cfg(test)]
mod tests {
    use parva_cli::{Game, SimStart};
    use parva_content::{DiskSource, Vfs};
    use parva_map_render::ShownLabel;

    use super::*;
    use crate::SandboxGame;
    use crate::client::panels::Panels;
    use crate::client::{ClientOptions, UI_FONTS, new_panels};
    use crate::sim::map::baked_map;

    struct Fixture {
        labels: ClientLabels,
        map: Arc<BakedMap>,
        text: TextSystem,
        snapshot: Snapshot,
        panels: Panels,
    }

    impl Fixture {
        /// The base game at its start, named in English, with every axis in.
        fn new() -> Fixture {
            let map = Arc::new(baked_map().expect("the map").clone());
            let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("content/base");
            let mut vfs = Vfs::new();
            vfs.add_layer("base", DiskSource::new(base).expect("the layer opens"))
                .expect("the layer is added");
            let compiler = SandboxGame.content_compiler().expect("the compiler");
            let db = Arc::new(compiler.build(&vfs).expect("valid content").db);
            let start = SimStart::New {
                scenario: parva_cli::DEFAULT_SCENARIO,
            };
            let snapshot = SandboxGame
                .build_sim(&db, 1, start)
                .expect("the simulation")
                .snapshot();
            let mut text = TextSystem::without_system_fonts();
            for font in UI_FONTS {
                text.fonts.register_font(font.to_vec()).expect("a font");
            }
            let mut labels = ClientLabels::new(&map);
            let panels = new_panels(&ClientOptions::default()).expect("the panels");
            labels.refresh(&snapshot, &map, panels.l10n(), &db);
            labels.wait();
            Fixture {
                labels,
                map,
                text,
                snapshot,
                panels,
            }
        }

        /// The names of the whole map.
        fn names(&mut self) -> Vec<String> {
            let viewport = Viewport::new(1280, 720);
            let mut camera = Camera::new(self.map.size());
            camera.fit(viewport);
            let frame =
                self.labels
                    .labels
                    .layout(&self.map, &mut self.text, &camera, viewport, 1.0);
            let names = frame.labels().iter().map(|l: &ShownLabel| l.text.clone());
            names.collect()
        }

        fn owners(&self) -> Vec<CountryId> {
            let provinces = self.snapshot.table::<ProvinceTable>().expect("provinces");
            provinces.owner_column().iter().copied().collect()
        }

        /// The key of the country named `name`.
        fn key(&self, name: &str) -> u32 {
            let db = &self.labels.named.as_ref().expect("named").1;
            let countries = self.snapshot.table::<CountryTable>().expect("countries");
            *self
                .labels
                .territories
                .iter()
                .find(|(_, territory)| {
                    let tag = countries.get_tag(territory.country).unwrap_or_default();
                    strings::country_name(self.panels.l10n(), db, tag) == name
                })
                .expect(name)
                .0
        }
    }

    #[test]
    fn a_country_that_holds_nothing_is_no_longer_named() {
        let mut fixture = Fixture::new();
        assert!(fixture.names().contains(&"Spain".to_owned()));
        let (spain, france) = (fixture.key("Spain"), fixture.key("France"));
        let mut owners = fixture.owners();
        let heir = fixture.labels.territories[&france].country;
        for owner in &mut owners {
            if !owner.is_none() && owner_key(*owner) == spain {
                *owner = heir;
            }
        }
        let asked = fixture
            .labels
            .assign(&fixture.map, |row| owners.get(row).copied());
        assert_eq!(asked, 1, "the heir alone");
        fixture.labels.wait();
        assert!(!fixture.labels.territories.contains_key(&spain));
        let names = fixture.names();
        assert!(!names.contains(&"Spain".to_owned()), "{names:?}");
        assert!(names.contains(&"France".to_owned()), "{names:?}");
    }

    #[test]
    fn an_answer_that_comes_late_does_not_replace_a_newer_one() {
        let mut fixture = Fixture::new();
        let italy = fixture.key("Italy");
        let territory = &fixture.labels.territories[&italy];
        let provinces = territory.provinces.clone();
        let axes = region_axes(&fixture.map, &provinces).expect("axes");
        let older = territory.answered + 1;
        fixture.labels.take(Done {
            owner: italy,
            request: older + 1,
            provinces: provinces.clone(),
            axes,
        });
        // An empty answer would take the name off the map.
        fixture.labels.take(Done {
            owner: italy,
            request: older,
            provinces,
            axes: Vec::new(),
        });
        assert!(fixture.names().contains(&"Italy".to_owned()));
        assert_eq!(fixture.labels.territories[&italy].answered, older + 1);
    }
}
