//! What a stress world is made of: the profile (how many rows), the loads (what runs each
//! tick) and the command line options that choose them.
//!
//! All of it changes what a run computes, so all of it is part of the game's identity: a save
//! or a replay of one world does not open in another.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::PathBuf;

/// Most actors a world may have.
pub const MAX_ACTORS: u32 = 10_000;
/// Most cohorts a world may have.
pub const MAX_COHORTS: u32 = 1_000_000;
/// Longest event queue a world may keep. A save holds at most 1,048,576 pending events, and
/// the queue also carries the commands of the actors between two ticks.
pub const MAX_QUEUE: u32 = 1_000_000;
/// Armies per actor.
pub const ARMIES_PER_ACTOR: u32 = 5;
/// The `economy` load has five population groups for every two workplaces.
const POPS_PER_WORKPLACES: (u32, u32) = (5, 2);

/// A named size of the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// 1,000 provinces, small enough for tests.
    S1k,
    /// 5,000 provinces.
    S5k,
    /// 10,000 provinces.
    S10k,
    /// 30,000 provinces, the point the tick budget is stated at.
    S30k,
}

impl Profile {
    /// Every profile, smallest first.
    pub const ALL: [Profile; 4] = [Profile::S1k, Profile::S5k, Profile::S10k, Profile::S30k];

    /// The name on the command line.
    pub const fn name(self) -> &'static str {
        match self {
            Profile::S1k => "s1k",
            Profile::S5k => "s5k",
            Profile::S10k => "s10k",
            Profile::S30k => "s30k",
        }
    }

    /// The rows of the profile.
    pub const fn shape(self) -> Shape {
        let (provinces, actors, cohorts, queue, pops) = match self {
            Profile::S1k => (1_000, 50, 10_000, 1_000, 10_000),
            Profile::S5k => (5_000, 200, 10_000, 1_000, 10_000),
            Profile::S10k => (10_000, 200, 100_000, 10_000, 100_000),
            Profile::S30k => (30_000, 1_000, 100_000, 10_000, 100_000),
        };
        Shape {
            provinces,
            actors,
            cohorts,
            queue,
            pops,
        }
    }
}

/// The row counts of a world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    /// Provinces: the map must have exactly this many.
    pub provinces: u32,
    /// Actors.
    pub actors: u32,
    /// Cohorts, the wide table.
    pub cohorts: u32,
    /// Events waiting in the queue.
    pub queue: u32,
    /// Population groups of the `economy` load, its own wide table; zero without the load.
    /// `--cohorts` does not change it.
    pub pops: u32,
}

impl Shape {
    /// Armies, [`ARMIES_PER_ACTOR`] for every actor.
    pub const fn armies(self) -> u32 {
        self.actors.saturating_mul(ARMIES_PER_ACTOR)
    }

    /// Workplaces of the `economy` load, two for every five population groups.
    pub const fn workplaces(self) -> u32 {
        self.pops / POPS_PER_WORKPLACES.0 * POPS_PER_WORKPLACES.1
    }
}

/// Something that happens in the world as time passes. The loads of [`Load::ALL`] run unless
/// they are switched off; those of [`Load::OPTIONAL`] run only when they are switched on, so
/// that a profile computes what it always has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Load {
    /// A few provinces, scattered over the table, are written every day.
    Scatter,
    /// Every column of every cohort is written once a month.
    Monthly,
    /// Armies move to a neighbouring province, which updates the location index.
    March,
    /// A queue of scheduled events that fire and are scheduled again.
    Events,
    /// Every actor sends itself a command once a month.
    Commands,
    /// Routes are searched from actors' capitals.
    Paths,
    /// Actors are played by `parva_ai`: they keep goals and give up to five orders a month.
    Ai,
    /// The recent past of the observed columns is kept, so that actors can know the world as
    /// old news: six of them, and two more with `economy`.
    Knowledge,
    /// Markets produce, consume, pay, tax, move people and set prices once a quarter, and
    /// every transfer goes through the ledger.
    Economy,
}

impl Load {
    /// The loads that run unless they are switched off.
    pub const ALL: [Load; 6] = [
        Load::Scatter,
        Load::Monthly,
        Load::March,
        Load::Events,
        Load::Commands,
        Load::Paths,
    ];

    /// The loads that run only when they are switched on.
    pub const OPTIONAL: [Load; 3] = [Load::Ai, Load::Knowledge, Load::Economy];

    /// Whether the load runs only when it is switched on.
    pub fn is_optional(self) -> bool {
        Load::OPTIONAL.contains(&self)
    }

    /// The name on the command line.
    pub const fn name(self) -> &'static str {
        match self {
            Load::Scatter => "scatter",
            Load::Monthly => "monthly",
            Load::March => "march",
            Load::Events => "events",
            Load::Commands => "commands",
            Load::Paths => "paths",
            Load::Ai => "ai",
            Load::Knowledge => "knowledge",
            Load::Economy => "economy",
        }
    }

    /// The letter that stands for the load in a game id.
    const fn code(self) -> char {
        match self {
            Load::Scatter => 's',
            Load::Monthly => 'm',
            Load::March => 'w',
            Load::Events => 'e',
            Load::Commands => 'c',
            Load::Paths => 'p',
            Load::Ai => 'a',
            Load::Knowledge => 'k',
            Load::Economy => 'y',
        }
    }
}

/// A profile with the changes a command line makes to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scenario {
    profile: Profile,
    shape: Shape,
    /// Loads of [`Load::ALL`] that do not run.
    off: BTreeSet<Load>,
    /// Loads of [`Load::OPTIONAL`] that run.
    on: BTreeSet<Load>,
}

impl Scenario {
    /// The profile as it is: its row counts and every load of [`Load::ALL`].
    pub fn new(profile: Profile) -> Scenario {
        Scenario {
            profile,
            shape: profile.shape(),
            off: BTreeSet::new(),
            on: BTreeSet::new(),
        }
    }

    /// The same world with `actors` actors (at most [`MAX_ACTORS`], at least one).
    #[must_use]
    pub fn with_actors(mut self, actors: u32) -> Scenario {
        self.shape.actors = actors.clamp(1, MAX_ACTORS);
        self
    }

    /// The same world with `cohorts` cohorts (at most [`MAX_COHORTS`]).
    #[must_use]
    pub fn with_cohorts(mut self, cohorts: u32) -> Scenario {
        self.shape.cohorts = cohorts.min(MAX_COHORTS);
        self
    }

    /// The same world with `queue` queued events (at most [`MAX_QUEUE`]).
    #[must_use]
    pub fn with_queue(mut self, queue: u32) -> Scenario {
        self.shape.queue = queue.min(MAX_QUEUE);
        self
    }

    /// The same world with `load`: switches an optional load on, and one that was switched
    /// off back on.
    #[must_use]
    pub fn with(mut self, load: Load) -> Scenario {
        if load.is_optional() {
            self.on.insert(load);
        } else {
            self.off.remove(&load);
        }
        self
    }

    /// The same world without `load`.
    #[must_use]
    pub fn without(mut self, load: Load) -> Scenario {
        if load.is_optional() {
            self.on.remove(&load);
        } else {
            self.off.insert(load);
        }
        self
    }

    /// The profile it starts from.
    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Whether `load` runs.
    pub fn runs(&self, load: Load) -> bool {
        if load.is_optional() {
            self.on.contains(&load)
        } else {
            !self.off.contains(&load)
        }
    }

    /// The row counts; the queue is empty when [`Load::Events`] is off and there are no
    /// population groups without [`Load::Economy`].
    pub fn shape(&self) -> Shape {
        let mut shape = self.shape;
        if !self.runs(Load::Events) {
            shape.queue = 0;
        }
        if !self.runs(Load::Economy) {
            shape.pops = 0;
        }
        shape
    }

    /// The game id: the profile, then every change to it, so that two worlds that compute
    /// different things never share one. A change that leaves the profile as it was is not
    /// written.
    ///
    /// Actors, cohorts and queue are written `a`, `c` and `q`; the loads that are off follow
    /// an `x`, one letter each (`s` scatter, `m` monthly, `w` march, `e` events, `c`
    /// commands, `p` paths), and the optional loads that are on follow an `o` (`a` ai, `k`
    /// knowledge, `y` economy). The engine takes a game id of 64 bytes at most; the longest of these is
    /// well below.
    pub fn id(&self) -> String {
        let mut id = format!("stress-{}", self.profile.name());
        let (shape, base) = (self.shape(), self.profile.shape());
        if shape.actors != base.actors {
            id.push_str(&format!("-a{}", shape.actors));
        }
        if shape.cohorts != base.cohorts {
            id.push_str(&format!("-c{}", shape.cohorts));
        }
        if self.runs(Load::Events) && shape.queue != base.queue {
            id.push_str(&format!("-q{}", shape.queue));
        }
        if !self.off.is_empty() {
            id.push_str("-x");
            id.extend(self.off.iter().map(|load| load.code()));
        }
        if !self.on.is_empty() {
            id.push_str("-o");
            id.extend(self.on.iter().map(|load| load.code()));
        }
        id
    }
}

/// The options of the `stress` binary that are not options of the shared commands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// The baked map to run on.
    pub map: Option<PathBuf>,
    /// The world to build.
    pub scenario: Option<Scenario>,
}

/// The usage of the options, printed with the help of the shared commands.
pub const USAGE: &str = "\
Stress world options, anywhere on the command line:
  --map <FILE>       baked map (make one with `parva gen-map --provinces 30000 -o s30k.pmap`)
  --profile <NAME>   s1k, s5k, s10k or s30k; its province count must be the map's
  --actors <N>       1 to 10000, instead of the profile's
  --cohorts <N>      0 to 1000000, instead of the profile's
  --queue <N>        0 to 1000000 queued events, instead of the profile's
  --with <LOADS>     comma separated: ai, knowledge, economy (off unless given)
  --without <LOADS>  comma separated: scatter, monthly, march, events, commands, paths,
                     ai, knowledge, economy
";

/// The value of one option, taken from `--name=value` or from the next argument.
fn value_of(
    name: &str,
    inline: Option<&str>,
    rest: &mut impl Iterator<Item = OsString>,
) -> Result<OsString, String> {
    inline
        .map(OsString::from)
        .or_else(|| rest.next())
        .ok_or_else(|| format!("{name} needs a value"))
}

fn text(name: &str, value: OsString) -> Result<String, String> {
    value
        .into_string()
        .map_err(|_| format!("the value of {name} is not UTF-8"))
}

fn count(name: &str, value: OsString, min: u32, max: u32) -> Result<u32, String> {
    let value = text(name, value)?;
    value
        .parse()
        .ok()
        .filter(|count| (min..=max).contains(count))
        .ok_or_else(|| format!("{name} takes a number from {min} to {max}, not `{value}`"))
}

/// The loads a comma separated value of `--with` or `--without` names, among `known`.
fn loads(value: &str, known: &[Load]) -> Result<Vec<Load>, String> {
    value
        .split(',')
        .map(|part| {
            known
                .iter()
                .copied()
                .find(|load| load.name() == part)
                .ok_or_else(|| {
                    let names: Vec<&str> = known.iter().map(|load| load.name()).collect();
                    format!("unknown load `{part}` ({})", names.join(", "))
                })
        })
        .collect()
}

fn set<T>(slot: &mut Option<T>, name: &str, value: T) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("{name} is given twice"));
    }
    Ok(())
}

/// Splits a command line (program name first) into the stress options and the arguments of
/// the shared commands.
///
/// # Errors
///
/// A message saying which option is wrong.
pub fn extract(args: Vec<OsString>) -> Result<(Options, Vec<OsString>), String> {
    let mut args = args.into_iter();
    let mut rest: Vec<OsString> = args.next().into_iter().collect();
    let (mut map, mut profile) = (None, None);
    let (mut actors, mut cohorts, mut queue) = (None, None, None);
    let mut on: Vec<Load> = Vec::new();
    let mut off: Vec<Load> = Vec::new();
    let every: Vec<Load> = Load::ALL.into_iter().chain(Load::OPTIONAL).collect();
    while let Some(arg) = args.next() {
        if arg == "--" {
            rest.push(arg);
            rest.extend(args.by_ref());
            break;
        }
        let Some(flag) = arg.to_str() else {
            rest.push(arg);
            continue;
        };
        let (name, inline) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (flag, None),
        };
        match name {
            "--map" => {
                let value = value_of(name, inline, &mut args)?;
                set(&mut map, name, PathBuf::from(value))?;
            }
            "--profile" => {
                let value = text(name, value_of(name, inline, &mut args)?)?;
                let found = Profile::ALL
                    .into_iter()
                    .find(|profile| profile.name() == value)
                    .ok_or_else(|| format!("unknown profile `{value}` (s1k, s5k, s10k, s30k)"))?;
                set(&mut profile, name, found)?;
            }
            "--actors" => {
                let value = value_of(name, inline, &mut args)?;
                set(&mut actors, name, count(name, value, 1, MAX_ACTORS)?)?;
            }
            "--cohorts" => {
                let value = value_of(name, inline, &mut args)?;
                set(&mut cohorts, name, count(name, value, 0, MAX_COHORTS)?)?;
            }
            "--queue" => {
                let value = value_of(name, inline, &mut args)?;
                set(&mut queue, name, count(name, value, 0, MAX_QUEUE)?)?;
            }
            "--with" => {
                let value = text(name, value_of(name, inline, &mut args)?)?;
                on.extend(loads(&value, &Load::OPTIONAL)?);
            }
            "--without" => {
                let value = text(name, value_of(name, inline, &mut args)?)?;
                off.extend(loads(&value, &every)?);
            }
            _ => rest.push(arg),
        }
    }
    let changed = actors.is_some()
        || cohorts.is_some()
        || queue.is_some()
        || !on.is_empty()
        || !off.is_empty();
    let scenario = match profile {
        Some(profile) => {
            let mut scenario = Scenario::new(profile);
            if let Some(actors) = actors {
                scenario = scenario.with_actors(actors);
            }
            if let Some(cohorts) = cohorts {
                scenario = scenario.with_cohorts(cohorts);
            }
            if let Some(queue) = queue {
                scenario = scenario.with_queue(queue);
            }
            let scenario = on.into_iter().fold(scenario, Scenario::with);
            Some(off.into_iter().fold(scenario, Scenario::without))
        }
        None if changed => {
            return Err(
                "--actors, --cohorts, --queue, --with and --without need --profile".to_owned(),
            );
        }
        None => None,
    };
    Ok((Options { map, scenario }, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(line: &str) -> Result<(Options, Vec<OsString>), String> {
        extract(line.split(' ').map(OsString::from).collect())
    }

    #[test]
    fn stress_options_are_taken_out_and_the_rest_is_left_in_order() {
        let (options, rest) = split(
            "stress --map m.pmap run --profile=s30k --years 1 --without march,paths --seed 2",
        )
        .unwrap();
        assert_eq!(options.map, Some(PathBuf::from("m.pmap")));
        let scenario = options.scenario.unwrap();
        assert_eq!(scenario.profile(), Profile::S30k);
        assert!(!scenario.runs(Load::March) && !scenario.runs(Load::Paths));
        assert!(scenario.runs(Load::Scatter));
        assert_eq!(rest, ["stress", "run", "--years", "1", "--seed", "2"]);
    }

    #[test]
    fn a_wrong_option_is_refused() {
        for line in [
            "stress --profile s2k",
            "stress --profile",
            "stress --profile s1k --profile s1k",
            "stress --profile s1k --actors 0",
            "stress --profile s1k --queue 1000001",
            "stress --profile s1k --without everything",
            "stress --profile s1k --with paths",
            "stress --with ai",
            "stress --queue 5",
        ] {
            assert!(split(line).is_err(), "{line}");
        }
    }

    #[test]
    fn the_id_names_every_change_and_nothing_else() {
        let plain = Scenario::new(Profile::S1k);
        assert_eq!(plain.id(), "stress-s1k");
        assert_eq!(plain.clone().with_actors(50).id(), "stress-s1k");
        assert_eq!(
            plain
                .clone()
                .with_actors(200)
                .with_queue(0)
                .without(Load::Paths)
                .without(Load::March)
                .id(),
            "stress-s1k-a200-q0-xwp"
        );
        // Without events there is no queue, whatever its length was to be.
        let quiet = plain.with_queue(5).without(Load::Events);
        assert_eq!(quiet.id(), "stress-s1k-xe");
        assert_eq!(quiet.shape().queue, 0);
    }

    #[test]
    fn optional_loads_run_only_when_they_are_switched_on() {
        let plain = Scenario::new(Profile::S1k);
        for load in Load::OPTIONAL {
            assert!(!plain.runs(load), "{}", load.name());
        }
        let both = plain.clone().with(Load::Knowledge).with(Load::Ai);
        assert!(both.runs(Load::Ai) && both.runs(Load::Knowledge));
        assert_eq!(both.id(), "stress-s1k-oak");
        assert_eq!(both.clone().without(Load::Ai).id(), "stress-s1k-ok");
        assert_eq!(
            both.without(Load::Knowledge).without(Load::March).id(),
            "stress-s1k-xw-oa"
        );
        assert_eq!(plain.clone().without(Load::Ai).id(), "stress-s1k");
        // The population of the economy is its own: `--cohorts` does not change it.
        let economy = plain.clone().with_cohorts(0).with(Load::Economy);
        assert_eq!(economy.id(), "stress-s1k-c0-oy");
        assert_eq!(economy.shape().pops, 10_000);
        assert_eq!(economy.shape().workplaces(), 4_000);
        assert_eq!(plain.shape().pops, 0);

        let (options, _) = split("stress --profile s1k --with ai,knowledge --without ai").unwrap();
        let scenario = options.scenario.unwrap();
        assert!(!scenario.runs(Load::Ai) && scenario.runs(Load::Knowledge));
    }

    #[test]
    fn every_id_is_one_the_engine_takes() {
        let every: Vec<Load> = Load::ALL.into_iter().chain(Load::OPTIONAL).collect();
        for profile in Profile::ALL {
            for set in 0..1u32 << every.len() {
                let scenario = Scenario::new(profile)
                    .with_actors(MAX_ACTORS)
                    .with_cohorts(MAX_COHORTS)
                    .with_queue(MAX_QUEUE);
                // A set bit switches a load away from what the profile does.
                let scenario = (0..).zip(every.iter().copied()).fold(
                    scenario,
                    |scenario, (bit, load): (u32, Load)| match set & (1 << bit) != 0 {
                        true if load.is_optional() => scenario.with(load),
                        true => scenario.without(load),
                        false => scenario,
                    },
                );
                let id = scenario.id();
                assert!(parva_host::is_valid_game_id(&id), "{id}");
            }
        }
    }
}
