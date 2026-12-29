//! A save of the stress world whose provinces or actors are not the profile's is
//! refused before its rows are read.

mod common;

use common::*;
use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
use parva_content::{ContentDb, DiskSource, Vfs};
use parva_save::{
    Expect, Limits, SaveError, SaveIdentity, SaveOptions, TableRegistry, encode_sim, load_save,
};
use stress::options::Load;
use stress::{Profile, Scenario, StressGame};

fn content(game: &StressGame) -> ContentDb {
    let mut vfs = Vfs::new();
    for layer in game.default_content_layers() {
        let source = DiskSource::new(&layer.path).expect("the layer opens");
        vfs.add_layer(layer.name, source)
            .expect("the layer is added");
    }
    let compiler = game.content_compiler().expect("the compiler builds");
    compiler.build(&vfs).expect("the content is valid").db
}

#[test]
fn a_save_with_other_row_counts_than_the_profile_is_refused() {
    let map = map(1_000);
    let game_of = |scenario: Scenario| StressGame::new(Some(scenario), Some(map.clone()));
    let scenario = Scenario::new(Profile::S1k).with(Load::Knowledge);
    let game = game_of(scenario.clone().with_actors(49));
    let db = content(&game);
    let start = SimStart::New {
        scenario: DEFAULT_SCENARIO,
    };
    let sim = game.build_sim(&db, SEED, start).expect("the world builds");
    let identity = SaveIdentity {
        game_id: game.id().to_owned(),
        game_version: game.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: game.map_fingerprint(),
    };
    let registry_of = |game: &StressGame| -> TableRegistry {
        game.content_registry(&db).expect("the registry builds")
    };
    let bytes = encode_sim(
        &sim,
        &identity,
        &registry_of(&game),
        &SaveOptions::default(),
    )
    .expect("the save encodes");
    let load = |game: &StressGame| {
        load_save(
            bytes.clone(),
            &registry_of(game),
            &Expect::default(),
            &Limits::default(),
        )
    };
    load(&game).expect("its own profile reads it");

    let other_actors = game_of(scenario.clone().with_actors(50));
    let other_provinces = game_of(
        Scenario::new(Profile::S5k)
            .with(Load::Knowledge)
            .with_actors(49),
    );
    for (game, table, expected, actual) in [
        (other_actors, "actor", 50, 49),
        (other_provinces, "province", 5_000, 1_000),
    ] {
        let error = load(&game).expect_err("another size");
        assert!(
            matches!(
                &error,
                SaveError::RowCount { table: found, expected: e, actual: a }
                    if found == table && *e == expected && *a == actual
            ),
            "{error}"
        );
    }
}
