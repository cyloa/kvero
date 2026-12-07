//! How a connection looks, from what the app knows and the UI toolkit does not: its
//! environment as a word and in colours, its engine as the lists name it, and where its
//! database is. The sidebar, the tabs, the status bar, the switcher, the connection form and
//! the strip over a safety question all ask here, so Local and a SQLite file read the same
//! everywhere.

use std::path::Path;

use kvero_core::config::{Connection, Env};
use kvero_core::driver::Engine;
use kvero_engine::LOCAL_CONNECTION_ID;
use kvero_ui::theme::{EnvColors, Swatch, Theme};

/// How a connection shows wherever it is named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnLook {
    /// The environment as a word ("prod", "local" for the Local scratch database), if it has
    /// one.
    pub word: Option<&'static str>,
    /// The environment's colours, if it has one.
    pub colors: Option<EnvColors>,
    /// Production shows as a solid block, the others as a tint.
    pub solid: bool,
    /// The engine as a word ("postgres"); "scratch" for Local.
    pub engine: &'static str,
    /// Where the profile's database is (see [`place`]).
    pub place: Option<String>,
}

impl ConnLook {
    /// The environment's word's colours: solid on production, tinted elsewhere.
    pub fn swatch(&self) -> Option<Swatch> {
        self.colors.map(|e| if self.solid { e.solid() } else { e.tinted() })
    }

    /// The colour of the connection's dot: its environment's, or `none` without one.
    pub fn dot(&self, none: u32) -> u32 {
        self.colors.map_or(none, |e| e.env)
    }
}

/// How `c` looks in `theme`.
pub fn look(theme: &Theme, c: &Connection) -> ConnLook {
    look_as(theme, c, c.env)
}

/// How `c` looks in `theme` in the environment `env` rather than its profile's: a protected
/// tab's question says production while the profile under it has changed.
pub fn look_as(theme: &Theme, c: &Connection, env: Option<Env>) -> ConnLook {
    if c.id == LOCAL_CONNECTION_ID {
        return ConnLook { word: Some("local"), colors: Some(theme.local), solid: false, engine: "scratch", place: place(c, None) };
    }
    ConnLook {
        word: env.map(Env::key),
        colors: env.map(|e| env_colors(theme, e)),
        solid: env == Some(Env::Prod),
        engine: c.engine.key(),
        place: place(c, c.database.as_deref()),
    }
}

/// The colours of an environment: prod red, staging yellow, dev green.
pub fn env_colors(theme: &Theme, env: Env) -> EnvColors {
    match env {
        Env::Prod => theme.prod,
        Env::Staging => theme.staging,
        Env::Dev => theme.dev,
    }
}

/// Where `c`'s `database` is, as the status bar and a safety question name it: "scratch" for
/// Local, a SQLite file by its file name, any other database by its name.
pub fn place(c: &Connection, database: Option<&str>) -> Option<String> {
    if c.id == LOCAL_CONNECTION_ID {
        return Some("scratch".to_string());
    }
    let d = database?;
    Some(match c.engine {
        Engine::Sqlite => Path::new(d).file_name().map_or(d.to_string(), |f| f.to_string_lossy().into_owned()),
        Engine::Postgres | Engine::Mssql | Engine::Mysql | Engine::AzureLogs => d.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_engine::local_connection;

    fn conn(engine: Engine, env: Option<Env>, database: Option<&str>) -> Connection {
        let mut c = Connection::new(engine);
        c.id = "erp".into();
        c.env = env;
        c.database = database.map(str::to_string);
        c
    }

    /// Local is its own word, colours and engine wherever it shows; production is solid; a
    /// connection without an environment has neither word nor colours.
    #[test]
    fn a_connection_looks_the_same_everywhere() {
        let t = Theme::default();
        let local = look(&t, &local_connection());
        assert_eq!(
            (local.word, local.colors, local.solid, local.engine, local.place.as_deref()),
            (Some("local"), Some(t.local), false, "scratch", Some("scratch"))
        );
        assert_eq!(local.swatch(), Some(t.local.tinted()));
        let prod = look(&t, &conn(Engine::Postgres, Some(Env::Prod), Some("erp")));
        assert_eq!((prod.word, prod.solid, prod.engine, prod.place.as_deref()), (Some("prod"), true, "postgres", Some("erp")));
        assert_eq!(prod.swatch(), Some(t.prod.solid()));
        let dev = look(&t, &conn(Engine::Mysql, Some(Env::Dev), None));
        assert_eq!((dev.swatch(), dev.place), (Some(t.dev.tinted()), None));
        let none = look(&t, &conn(Engine::Mssql, None, None));
        assert_eq!((none.word, none.colors, none.dot(t.fg_faint)), (None, None, t.fg_faint));
    }

    /// A SQLite file is named by its file name; a protected tab's question shows production
    /// whatever its profile says now.
    #[test]
    fn a_sqlite_file_by_its_name_and_a_question_as_production() {
        let t = Theme::default();
        let file = conn(Engine::Sqlite, Some(Env::Dev), Some("/srv/data/erp.sqlite"));
        assert_eq!(look(&t, &file).place.as_deref(), Some("erp.sqlite"));
        assert_eq!(place(&file, Some("/tmp/other.db")).as_deref(), Some("other.db"));
        let asked = look_as(&t, &file, Some(Env::Prod));
        assert_eq!((asked.word, asked.colors, asked.solid), (Some("prod"), Some(t.prod), true));
    }
}
