use super::*;

#[test]
fn settings_default_and_validate() {
    let (s, _) = Settings::parse("").unwrap();
    assert_eq!(&s, &Settings::default());
    assert_eq!(s.row_page, 1000);
    assert_eq!(s.memory_budget_bytes(), 256 * 1024 * 1024);
    assert_eq!(s.keepalive(), Some(Duration::from_secs(30)));
    assert_eq!(s.paused_timeout(), Some(Duration::from_secs(600)));
    assert_eq!(s.cell_viewer_bytes(), 32 * 1024 * 1024);

    // The cell viewer shows values up to 1 GB whole, at least 1 MB.
    let (s, problems) = Settings::parse("[results]\ncell_viewer_mb = 100\n").unwrap();
    assert_eq!((s.cell_viewer_bytes(), problems.len()), (100 * 1024 * 1024, 0));
    let (s, problems) = Settings::parse("[results]\ncell_viewer_mb = 0\n").unwrap();
    assert_eq!(s.cell_viewer_mb, 32);
    assert_eq!(problems.iter().map(|p| p.to_string()).collect::<Vec<_>>(), ["[results], field \"cell_viewer_mb\": 0 is outside 1 to 1024; using 32"]);

    let text = "# mine\n[font]\nmono = \"JetBrains Mono\" # the good one\neditor_size = 13\n\n[results]\nrow_page = 5\ncolour = 1\n";
    let (s, problems) = Settings::parse(text).unwrap();
    assert_eq!(s.mono_font.as_deref(), Some("JetBrains Mono"));
    assert_eq!(s.editor_size, 13.0);
    assert_eq!(s.row_page, 1000);
    let shown: Vec<String> = problems.iter().map(|p| p.to_string()).collect();
    assert_eq!(shown, ["[results], field \"colour\": unknown setting, ignored", "[results], field \"row_page\": 5 is outside 10 to 1000000; using 1000",]);
}

/// `[azure] view` hides the Azure view of the activity bar; it shows unless the file says so.
#[test]
fn the_azure_view_has_a_setting() {
    assert!(Settings::default().azure_view);
    let (s, problems) = Settings::parse("[azure]\nview = false\ncli = \"az\"\n").unwrap();
    assert_eq!((s.azure_view, problems.len()), (false, 0));
    let (s, problems) = Settings::parse("[azure]\nview = \"no\"\n").unwrap();
    assert!(s.azure_view);
    assert_eq!(problems.len(), 1, "{problems:?}");
}

/// `[azure] cli` names the Azure CLI that Entra ID logins run; without it `az` is looked up.
#[test]
fn the_azure_cli_has_a_setting() {
    assert_eq!(Settings::default().azure_cli, None);
    let (s, problems) = Settings::parse("[azure]\ncli = \"~/.local/bin/az\"\n").unwrap();
    assert_eq!((s.azure_cli.as_deref(), problems.len()), (Some("~/.local/bin/az"), 0));
}

/// Every kind of problem a `settings.toml` can have, as the user reads it: what no setting reads
/// first, in the order of the file, then each wrong value as it is read, with the default it
/// keeps. Every setting of a section is known, whatever its value.
#[test]
fn every_problem_names_its_section_and_setting() {
    let text = "colours = 1\n[font]\nui = 12\nmono = \"  \"\nui_size = 100\neditor_size = \"big\"\ngrid_size = 9\nshape = 1\n\
                [results]\nrow_page = 500.5\nmemory_budget_mb = 8\npaused_timeout_minutes = 0\n\
                [debug]\ncrash_dumps = \"yes\"\n[ssh.extra]\nhost = \"h\"\n";
    let (s, problems) = Settings::parse(text).unwrap();
    let shown: Vec<String> = problems.iter().map(|p| p.to_string()).collect();
    assert_eq!(
        shown,
        [
            "file, field \"colours\": unknown section, ignored",
            "[font], field \"shape\": unknown setting, ignored",
            "[ssh], field \"extra\": unknown setting, ignored",
            "[font], field \"ui\": expected a string, found integer",
            "[font], field \"ui_size\": 100 is outside 6 to 72; using 9.75",
            "[font], field \"editor_size\": expected a number, found string; using 9.75",
            "[results], field \"memory_budget_mb\": 8 is outside 16 to 65536; using 256",
            "[debug], field \"crash_dumps\": expected true or false, found string; using false",
        ]
    );
    assert!(problems.iter().all(|p| p.severity == Severity::Warning), "a wrong setting keeps its default");
    let want = Settings { grid_size: 9.0, row_page: 500, paused_timeout_minutes: 0, ..Settings::default() };
    assert_eq!(s, want);
    let (_, problems) = Settings::parse("font = 1\n[results]\n").unwrap();
    assert_eq!(problems.iter().map(|p| p.to_string()).collect::<Vec<_>>(), ["file, field \"font\": expected a [section]"]);
}

/// A folder of a test's own, which goes with it.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        let dir = std::env::temp_dir().join(format!("kvero-core-test-{}", crate::config::generate_id(&[])));
        std::fs::create_dir(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// `text` in a file, changed from what it says by `change`; the file's text after it.
fn changed(text: &str, change: impl FnOnce(&mut Settings)) -> String {
    let dir = Folder::new();
    let path = dir.0.join("settings.toml");
    std::fs::write(&path, text).unwrap();
    let (was, _) = Settings::load(&path).unwrap();
    let mut new = was.clone();
    change(&mut new);
    let (now, _) = Settings::change(&path, &was, &new, &[]).unwrap();
    assert_eq!(now, new, "the file says what was asked for");
    assert_eq!(Settings::load(&path).unwrap().0, new);
    std::fs::read_to_string(&path).unwrap()
}

/// A change touches the settings that changed and nothing else: comments, order, spacing,
/// unknown keys and a value written another way that means the same stay.
#[test]
fn a_change_leaves_the_rest_of_the_file() {
    let text = "# mine\n[results]   # rows\nrow_page =  500 # enough\ncolour = 1\nmemory_budget_mb = 256\n\n[font]\nui_size = 13.0\nmono = 'JetBrains Mono'\n";
    assert_eq!(changed(text, |_| {}), text);
    let got = changed(text, |s| {
        s.row_page = 2000;
        s.grid_size = 10.1;
    });
    let want = "# mine\n[results]   # rows\nrow_page =  2000 # enough\ncolour = 1\nmemory_budget_mb = 256\n\n[font]\nui_size = 13.0\nmono = 'JetBrains Mono'\ngrid_size = 10.1\n";
    assert_eq!(got, want);
    // Back at the default, a setting the file names keeps its line; a font that is given up goes.
    let got = changed(text, |s| {
        s.ui_size = 9.75;
        s.mono_font = None;
    });
    assert_eq!(got, "# mine\n[results]   # rows\nrow_page =  500 # enough\ncolour = 1\nmemory_budget_mb = 256\n\n[font]\nui_size = 9.75\n");
}

/// Every setting is written where the reader looks for it: a file made from nothing with each
/// at another value than its default reads back as those, without a problem, and holds each once.
#[test]
fn every_setting_is_written() {
    let all = Settings {
        ui_font: Some("Inter".into()),
        mono_font: Some("JetBrains Mono".into()),
        ui_size: 10.5,
        editor_size: 13.0,
        grid_size: 9.1,
        row_page: 5000,
        memory_budget_mb: 512,
        cell_viewer_mb: 64,
        keepalive_secs: 0,
        paused_timeout_minutes: 30,
        crash_dumps: true,
        azure_cli: Some("~/.local/bin/az".into()),
        azure_view: false,
    };
    let dir = Folder::new();
    // The folder does not exist yet either.
    let path = dir.0.join("kvero").join("settings.toml");
    let (now, problems) = Settings::change(&path, &Settings::default(), &all, &[]).unwrap();
    assert_eq!((&now, problems.len()), (&all, 0));
    let want = "[font]\nui = \"Inter\"\nmono = \"JetBrains Mono\"\nui_size = 10.5\neditor_size = 13\ngrid_size = 9.1\n\n\
                [results]\nrow_page = 5000\nmemory_budget_mb = 512\ncell_viewer_mb = 64\npaused_timeout_minutes = 30\n\n\
                [ssh]\nkeepalive_seconds = 0\n\n[azure]\ncli = \"~/.local/bin/az\"\nview = false\n\n[debug]\ncrash_dumps = true\n";
    assert_eq!(std::fs::read_to_string(&path).unwrap(), want);
    // Nothing changed: no file is made.
    let none = dir.0.join("none.toml");
    Settings::change(&none, &all, &all, &[]).unwrap();
    assert!(!none.exists());
}

/// A section the file does not have goes to its end, under the comments that end it, whatever
/// shape the others have.
#[test]
fn a_new_section_goes_to_the_end() {
    let rows = |s: &mut Settings| s.row_page = 50;
    assert_eq!(changed("# only a comment\n", rows), "# only a comment\n\n[results]\nrow_page = 50\n");
    assert_eq!(changed("[font]\nui_size = 12\n# grid_size = 14", rows), "[font]\nui_size = 12\n# grid_size = 14\n\n[results]\nrow_page = 50\n");
    // An inline table takes the setting where it is; how toml_edit spaces it there is its own.
    let inline = changed("results = { cell_viewer_mb = 8 }\n", rows);
    assert!(inline.starts_with("results = { cell_viewer_mb = 8") && inline.lines().count() == 1, "{inline}");
    assert_eq!(changed("results.cell_viewer_mb = 8\n", rows), "results.cell_viewer_mb = 8\nresults.row_page = 50\n");
}

/// What changed in the file since the form read it stays, unless the form changed it too; a
/// wrong value gives way to the one in use.
#[test]
fn a_change_goes_onto_what_the_file_says_now() {
    let dir = Folder::new();
    let path = dir.0.join("settings.toml");
    std::fs::write(&path, "[results]\nrow_page = 500\nmemory_budget_mb = 8\n").unwrap();
    let (was, wrong) = Settings::load(&path).unwrap();
    assert_eq!(wrong.len(), 1);
    let new = Settings { row_page: 700, ..was.clone() };
    std::fs::write(&path, "[results]\nrow_page = 600\nmemory_budget_mb = 8\ncell_viewer_mb = 4\n").unwrap();
    let (now, problems) = Settings::change(&path, &was, &new, &wrong).unwrap();
    assert_eq!((now.row_page, now.memory_budget_mb, now.cell_viewer_mb, problems.len()), (700, 256, 4, 0));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[results]\nrow_page = 700\nmemory_budget_mb = 256\ncell_viewer_mb = 4\n");
}

/// Values nobody changed stay as they are written, comments and all: rounded ones, blank ones,
/// and wrong ones, unless the form showed what is wrong with them, which `wrong` says.
#[test]
fn a_value_nobody_changed_stays_as_written() {
    let text = "[font]\nui = 7 # my font\n\n[results]\nrow_page = 5\ncell_viewer_mb = 2.5 # rounded\n\n[azure]\ncli = \"\" # fill in later\nview = \"no\"\n";
    let got = changed(text, |s| s.grid_size = 11.0);
    assert_eq!(got, text.replace("# my font\n", "# my font\ngrid_size = 11\n"));

    let dir = Folder::new();
    let path = dir.0.join("settings.toml");
    std::fs::write(&path, text).unwrap();
    let (was, wrong) = Settings::load(&path).unwrap();
    assert_eq!(wrong.len(), 3, "{wrong:?}");
    let (now, problems) = Settings::change(&path, &was, &was, &wrong).unwrap();
    assert_eq!((now, problems.len()), (was, 0));
    let want = "[font]\n\n[results]\nrow_page = 1000\ncell_viewer_mb = 2.5 # rounded\n\n[azure]\ncli = \"\" # fill in later\nview = true\n";
    assert_eq!(std::fs::read_to_string(&path).unwrap(), want);
}

/// A file from an editor on Windows keeps its line ends and its byte order mark, and is not
/// written at all when nothing changed.
#[test]
fn line_ends_and_the_byte_order_mark_stay() {
    let text = "\u{feff}# mine\r\n[results]\r\nrow_page = 500 # enough\r\n";
    assert_eq!(changed(text, |_| {}), text);
    let got = changed(text, |s| {
        s.row_page = 600;
        s.crash_dumps = true;
    });
    assert_eq!(got, "\u{feff}# mine\r\n[results]\r\nrow_page = 600 # enough\r\n\r\n[debug]\r\ncrash_dumps = true\r\n");
}

/// A file that cannot be read as settings is not written over.
#[test]
fn a_broken_file_is_left_alone() {
    let dir = Folder::new();
    let path = dir.0.join("settings.toml");
    let (was, new) = (Settings::default(), Settings { row_page: 50, ..Settings::default() });
    for (text, why) in [("[results\nrow_page = 5\n", "line 1"), ("results = 1\n", "\"results\" is not a [results] section")] {
        std::fs::write(&path, text).unwrap();
        let e = Settings::change(&path, &was, &new, &[]).unwrap_err();
        assert!(e.reason().contains(why), "{}", e.reason());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }
}
