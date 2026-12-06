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
}

// Pinned, so a file that changed upstream is refused instead of being drawn
// by the shell unseen.
const LOGOS: [Logo; 3] = [
    Logo {
        file: "claude.svg",
        url: "https://thesvg.org/icons/claude/default.svg",
        sha256: "5119ef950a0d648b3fd62865791e73f07f32e18ddab84e4f21160f8c641c0f5f",
    },
    Logo {
        file: "claude-symbolic.svg",
        url: "https://thesvg.org/icons/claude/mono.svg",
        sha256: "2d6fda79eb18ddccca35b799eeb3cece0dfabc22520ce3b10abd25668df9fa93",
    },
    // Codex has only a black logo there; the extension recolours it to the
    // text colour in both icon styles.
    Logo {
        file: "codex-symbolic.svg",
        url: "https://thesvg.org/icons/codex/default.svg",
        sha256: "627cd8b8108038310b98b0bd35f244ee7422b7c0a08355f6beeead1ad0cd457e",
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
                .map_err(|e| network_error("thesvg.org", e))?;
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
        files.push((logo.file, body));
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
            },
            Logo {
                file: "b.svg",
                url: "https://example.invalid/b",
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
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
            },
            Logo {
                file: "b.svg",
                url: "https://example.invalid/b",
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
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
