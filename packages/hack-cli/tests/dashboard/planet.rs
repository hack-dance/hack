use super::{Fixture, Pty};
use std::path::Path;

fn fixture() -> Fixture {
    let f = Fixture::new();
    for tool in ["hack-cli-compat", "chafa"] {
        f.script(tool, r#"echo unexpected >> "$HOME/helper";exit 42"#);
    }
    f
}

fn play(f: &Fixture, exe: &Path, args: &[&str], interrupt: i32) {
    let mut term = Pty::spawn(f.command_at(exe).args(["the", "planet"]).args(args));
    term.until(|t| {
        t.shows("HACK THE PLANET") && t.shows("CTRL+C TO EXIT") && t.shows("CONNECTION")
    });
    term.until(|t| t.shows("TRACE 2") || t.shows("TRACE 3") || t.shows("TRACE 4"));
    if interrupt == 0 {
        term.send(b"\x03");
        term.finish(0);
    } else {
        assert_eq!(unsafe { libc::kill(term.child.id() as i32, interrupt) }, 0);
        term.finish(if interrupt == libc::SIGINT {
            0
        } else {
            128 + interrupt
        });
    }
    assert!(term.sent("\x1b[?25h"));
    assert!(!f.path.join("helper").exists());
}

#[test]
fn the_planet_animates_on_the_real_tty_and_restores_it() {
    let f = fixture();
    play(&f, &f.binary, &["--variant", " CuT "], 0);
    play(&f, &f.binary, &["--variant=mash", "--loop"], libc::SIGINT);
    play(&f, &f.binary, &["--variant", "cycle"], libc::SIGTERM);
}

#[test]
fn the_planet_checks_variant_before_terminal_access() {
    let f = fixture();
    for variant in ["cut", "mash", "cycle", "random", "", "wrong"] {
        let out = f
            .cmd()
            .args(["the", "planet", "--variant", variant])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        if variant == "wrong" {
            assert!(
                String::from_utf8(out.stderr)
                    .unwrap()
                    .contains("Invalid --variant: wrong")
            );
        } else {
            assert_eq!(
                out.stderr,
                b"This command must be run in an interactive TTY.\n"
            );
        }
    }
    assert!(!f.path.join("helper").exists());
}

#[test]
#[ignore = "requires a compiled TypeScript reference"]
fn compare_planet_rejection_and_interactive_interrupt() {
    let f = fixture();
    let reference = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    let reference = Path::new(&reference);
    for args in [
        &[][..],
        &["--variant"],
        &["--variant", "INVALID"],
        &["--variant=cycle", "--loop"],
    ] {
        let capture = |exe: &Path| {
            f.command_at(exe)
                .args(["the", "planet"])
                .args(args)
                .output()
                .unwrap()
        };
        let rust = capture(&f.binary);
        let ts = capture(reference);
        assert_eq!(rust.status.code(), ts.status.code());
        assert_eq!(rust.stdout, ts.stdout);
        assert_eq!(rust.stderr, ts.stderr);
    }
    for exe in [&f.binary, reference] {
        play(&f, exe, &["--variant", "cycle", "--loop"], libc::SIGINT);
    }
}
