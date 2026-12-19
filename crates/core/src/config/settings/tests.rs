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
