// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

//! `tokensonar icons fetch`: saves the official Claude and Codex logos where
//! the GNOME extension looks for them. The project ships icons of its own;
//! the logos are trademarks, so each user downloads them for their own use.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config;
use crate::usage::{http_agent, network_error};

struct Logo {
    file: &'static str,
    url: &'static str,
    sha256: &'static str,
    /// Text replaced in the checked file, each `from` exactly once.
    edits: &'static [(&'static str, &'static str)],
}

// From LobeHub Icons (MIT), pinned by version and digest, so a file that
// changed on the way is refused instead of being drawn by the shell unseen.
const LOGOS: [Logo; 4] = [
    Logo {
        file: "claude.svg",
        url: "https://unpkg.com/@lobehub/icons-static-svg@1.107.0/icons/claude-color.svg",
        sha256: "a3101f3047a119aa11825ad9369510f0c472428c8c52d420e31bc62db44a8364",
        edits: &[],
    },
    Logo {
        file: "claude-symbolic.svg",
        url: "https://unpkg.com/@lobehub/icons-static-svg@1.107.0/icons/claude.svg",
        sha256: "365a70a7eb3956d9b9a96086058ebe04e1dbd8e291a756ad964e8a283fbd6d38",
        edits: &[],
    },
    // The colour logo sits on a white tile, a white square on a dark top
    // bar: drop the tile and the margin it leaves, so the logo is as big as
    // the black-and-white one.
    Logo {
        file: "codex.svg",
        url: "https://unpkg.com/@lobehub/icons-static-svg@1.107.0/icons/codex-color.svg",
        sha256: "4a2f43ce46b5b6e3722c95088f88d26ef91e6a8c2e598e70642a1c54367386e4",
        edits: &[
            (
                r##"<path d="M19.503 0H4.496A4.496 4.496 0 000 4.496v15.007A4.496 4.496 0 004.496 24h15.007A4.496 4.496 0 0024 19.503V4.496A4.496 4.496 0 0019.503 0z" fill="#fff"></path>"##,
                "",
            ),
            (r#"viewBox="0 0 24 24""#, r#"viewBox="3 3 18 18""#),
        ],
    },
    Logo {
        file: "codex-symbolic.svg",
        url: "https://unpkg.com/@lobehub/icons-static-svg@1.107.0/icons/codex.svg",
        sha256: "d08b4e824cd6727e89617f59e4737273ff53e44c1da849d016dd64dfd08b33e1",
        edits: &[],
    },
];

/// Where the extension looks: `$XDG_DATA_HOME/tokensonar/icons`.
pub fn icons_dir() -> Result<PathBuf> {
    Ok(config::xdg_dir("XDG_DATA_HOME", ".local/share")?.join("tokensonar/icons"))
}

pub fn run() -> Result<()> {
    let agent = http_agent();
    let dir = icons_dir()?;
    fetch(
        |url| {
            let mut response = agent
                .get(url)
                .call()
                .map_err(|e| network_error(host(url), e))?;
            let status = response.status();
            if !status.is_success() {
                bail!("{url}: HTTP {}", status.as_u16());
            }
            response
                .body_mut()
                .read_to_vec()
                .with_context(|| format!("reading {url} failed"))
        },
        &LOGOS,
        &dir,
    )?;
    println!(
        "Saved the Claude and Codex logos in {}.\n\
         They are trademarks of Anthropic and OpenAI: keep them for your own use.\n\
         The top bar shows them within seconds; delete that folder to go back to\n\
         the built-in icons.",
        dir.display()
    );
    Ok(())
}

/// Checks every logo before writing any, and writes them all before putting
/// any in place. A failed write or rename removes the files not yet in place;
/// logos already renamed stay.
fn fetch(
    get: impl Fn(&str) -> Result<Vec<u8>>,
    logos: &[Logo],
    dir: &Path,
) -> Result<()> {
    let mut files = Vec::new();
    for logo in logos {
        let body = get(logo.url)?;
        let digest = sha256_hex(&body);
        if digest != logo.sha256 {
            bail!(
                "{} is not the file this version expects (sha256 {digest}); \
                 nothing was saved",
                logo.url
            );
        }
        files.push((logo.file, edited(body, logo)?));
    }
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut partials = Vec::new();
    for (file, body) in &files {
        let partial = dir.join(format!(".{file}.partial"));
        if let Err(e) = fs::write(&partial, body) {
            for written in partials.iter().chain([&partial]) {
                let _ = fs::remove_file(written);
            }
            return Err(e).with_context(|| format!("writing {}", partial.display()));
        }
        partials.push(partial);
    }
    for (i, ((file, _), partial)) in files.iter().zip(&partials).enumerate() {
        let path = dir.join(file);
        if let Err(e) = fs::rename(partial, &path) {
            for left in &partials[i..] {
                let _ = fs::remove_file(left);
            }
            return Err(e).with_context(|| format!("saving {}", path.display()));
        }
    }
    Ok(())
}

fn edited(body: Vec<u8>, logo: &Logo) -> Result<Vec<u8>> {
    if logo.edits.is_empty() {
        return Ok(body);
    }
    let mut text = String::from_utf8(body)
        .with_context(|| format!("{} is not UTF-8 text", logo.url))?;
    for (from, to) in logo.edits {
        // Overlapping matches count too: "aa" is twice in "aaa".
        let once = text.find(from).filter(|&at| {
            let next = at + text[at..].chars().next().map_or(1, char::len_utf8);
            !from.is_empty() && !text[next..].contains(from)
        });
        let Some(at) = once else {
            bail!("{}: expected {from:?} exactly once", logo.url);
        };
        text.replace_range(at..at + from.len(), to);
    }
    Ok(text.into_bytes())
}

fn host(url: &str) -> &str {
    url.split('/').nth(2).unwrap_or(url)
}

fn sha256_hex(data: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("tokensonar-icons-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn sha256_hex_matches_known_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn saves_every_file_that_matches() {
        let dir = temp_dir("saved");
        let logos = [
            Logo {
                file: "a.svg",
                url: "https://example.invalid/a",
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                edits: &[],
            },
            Logo {
                file: "b.svg",
                url: "https://example.invalid/b",
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                edits: &[],
            },
        ];
        fetch(|_| Ok(b"abc".to_vec()), &logos, &dir).unwrap();
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["a.svg", "b.svg"]);
        assert_eq!(fs::read(dir.join("a.svg")).unwrap(), b"abc");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_write_leaves_no_file_behind() {
        let dir = temp_dir("write");
        fs::create_dir_all(dir.join(".b.svg.partial")).unwrap();
        let logos = [
            Logo {
                file: "a.svg",
                url: "https://example.invalid/a",
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                edits: &[],
            },
            Logo {
                file: "b.svg",
                url: "https://example.invalid/b",
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                edits: &[],
            },
        ];
        assert!(fetch(|_| Ok(b"abc".to_vec()), &logos, &dir).is_err());
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, [".b.svg.partial"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_rename_leaves_no_partial_file() {
        let dir = temp_dir("rename");
        fs::create_dir_all(dir.join("b.svg")).unwrap();
        let logos = ["a.svg", "b.svg", "c.svg"].map(|file| Logo {
            file,
            url: "https://example.invalid/x",
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            edits: &[],
        });
        let err = fetch(|_| Ok(b"abc".to_vec()), &logos, &dir).unwrap_err();
        assert!(err.to_string().contains("b.svg"), "{err}");
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["a.svg", "b.svg"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn edits_are_applied_after_the_check() {
        let dir = temp_dir("edits");
        let logos = [Logo {
            file: "a.svg",
            url: "https://example.invalid/a",
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            edits: &[("b", ""), ("c", "xy")],
        }];
        fetch(|_| Ok(b"abc".to_vec()), &logos, &dir).unwrap();
        assert_eq!(fs::read(dir.join("a.svg")).unwrap(), b"axy");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_edit_that_does_not_match_once_saves_nothing() {
        let dir = temp_dir("edit-miss");
        let edits: [&[(&str, &str)]; 3] = [&[("z", "")], &[("", "z")], &[("bb", "")]];
        for edits in edits {
            let logos = [Logo {
                file: "a.svg",
                url: "https://example.invalid/a",
                sha256: "01d162a5c95d4698c0a3e766ae80d85994b549b877ed275803725f43dadc83bd",
                edits,
            }];
            let err = fetch(|_| Ok(b"abbb".to_vec()), &logos, &dir).unwrap_err();
            assert!(err.to_string().contains("exactly once"), "{err}");
            assert!(!dir.exists());
        }
    }

    #[test]
    fn host_is_the_url_authority() {
        assert_eq!(host(LOGOS[0].url), "unpkg.com");
    }

    #[test]
    fn a_changed_file_saves_nothing() {
        let dir = temp_dir("changed");
        let err = fetch(|_| Ok(b"<svg/>".to_vec()), &LOGOS, &dir).unwrap_err();
        assert!(err.to_string().contains("nothing was saved"), "{err}");
        assert!(!dir.exists());
    }

    #[test]
    fn a_failed_download_saves_nothing() {
        let dir = temp_dir("failed");
        let err = fetch(|url| bail!("{url}: HTTP 404"), &LOGOS, &dir).unwrap_err();
        assert!(err.to_string().contains("HTTP 404"), "{err}");
        assert!(!dir.exists());
    }
}
