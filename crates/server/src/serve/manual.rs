//! The manual page, `assets/wartend.1`: the sections clap_mangen writes from the command line's
//! definition, then exit status, environment, files and see also.

use clap::CommandFactory as _;
use clap_mangen::roff::{Roff, bold, roman};

use super::Args;

const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/wartend.1");

/// Writes an indented paragraph: `term` in bold, then `text`.
fn entry(roff: &mut Roff, term: &str, text: &str) {
    roff.control("TP", []);
    roff.text([bold(term)]);
    roff.text([roman(text)]);
}

fn manual() -> String {
    let command = Args::command();
    let man = clap_mangen::Man::new(command.clone())
        .source("warte")
        .manual("warte");
    let mut page = Vec::new();
    for render in [
        clap_mangen::Man::render_title,
        clap_mangen::Man::render_name_section,
        clap_mangen::Man::render_synopsis_section,
        clap_mangen::Man::render_description_section,
        clap_mangen::Man::render_options_section,
    ] {
        render(&man, &mut page).expect("writing to memory");
    }
    let mut roff = Roff::new();

    // clap_mangen's own section names a page per command, which wartend doesn't have.
    roff.control("SH", ["COMMANDS"]);
    for subcommand in command.get_subcommands() {
        let names: Vec<&str> = std::iter::once(subcommand.get_name())
            .chain(subcommand.get_visible_aliases())
            .collect();
        let about = subcommand
            .get_about()
            .expect("every command says what it does")
            .to_string();
        entry(&mut roff, &names.join(", "), &about);
    }

    roff.control("SH", ["EXIT STATUS"]);
    entry(
        &mut roff,
        "0",
        "wartend ended: serving this machine alone, a few seconds after its last window and session; with --pair, once it printed the addresses; with tui, when you left the view.",
    );
    entry(
        &mut roff,
        "1",
        "wartend couldn't start or serve, or couldn't reach the wartend that runs.",
    );
    entry(&mut roff, "2", "The command line was wrong.");

    roff.control("SH", ["ENVIRONMENT"]);
    entry(
        &mut roff,
        "CLAUDE_BIN",
        "The Claude Code program to run; claude on the PATH if unset.",
    );
    entry(
        &mut roff,
        "CLAUDE_CONFIG_DIR",
        "Claude Code's configuration folder; ~/.claude if unset.",
    );
    entry(
        &mut roff,
        "DIOXUS_PUBLIC_PATH",
        "The folder of the page's files; public beside wartend if unset. The user service sets it.",
    );
    entry(
        &mut roff,
        "RUST_LOG",
        "Which messages are logged to standard error, as a tracing-subscriber filter; warten=info,warte_host=info,warte_core=info if unset.",
    );
    entry(
        &mut roff,
        "XDG_STATE_HOME, XDG_RUNTIME_DIR",
        "Where the files below are kept.",
    );

    roff.control("SH", ["FILES"]);
    entry(
        &mut roff,
        "$XDG_RUNTIME_DIR/warte/",
        "The socket the windows on this machine reach wartend by.",
    );
    entry(
        &mut roff,
        "$XDG_STATE_HOME/wartend/",
        "The certificate wartend makes on its first start, and the devices that joined, each with a token of its own (~/.local/state if unset). Remove it to make the certificate anew: every device pairs again then.",
    );

    roff.control("SH", ["SEE ALSO"]);
    roff.text([roman("warten(1)")]);
    roff.control("br", []);
    roff.text([roman(concat!("Warte: ", env!("CARGO_PKG_REPOSITORY")))]);

    roff.to_writer(&mut page).expect("writing to memory");
    String::from_utf8(page).expect("roff is UTF-8")
}

#[test]
fn the_manual_matches_the_command_line() {
    let kept = std::fs::read_to_string(PATH)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        kept == manual(),
        "assets/wartend.1 is out of date: cargo test -p warte-server --features server -- --ignored write_the_manual"
    );
}

#[test]
#[ignore = "writes assets/wartend.1"]
fn write_the_manual() {
    std::fs::write(PATH, manual()).expect("assets/ is writable");
}
