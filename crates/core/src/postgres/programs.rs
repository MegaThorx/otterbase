//! Finds the programs that come with PostgreSQL.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::transfer::Program;

/// Every version of a program that is installed, the user's favorite first.
/// This starts each of them, so it doesn't belong on the interface thread.
pub fn installed(name: &str, folder: Option<&Path>) -> Vec<Program> {
    let folders = match folder {
        Some(folder) => vec![folder.to_owned()],
        None => usual_folders(),
    };
    let mut found: Vec<Program> = Vec::new();
    for folder in folders {
        let path = folder.join(name);
        if !path.is_file() || found.iter().any(|known| same(&known.path, &path)) {
            continue;
        }
        // Answers at once, without looking for a server.
        let output = Command::new(&path).arg("--version").output();
        let Some(output) = output.ok().filter(|output| output.status.success()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let version = version(&text);
        if major(version) > 0 {
            found.push(Program {
                path,
                version: version.to_owned(),
                major: major(version),
            });
        }
    }
    found
}

/// The number in `psql (PostgreSQL) 18.1 (Debian 18.1-1)`.
fn version(text: &str) -> &str {
    let version = text.split(") ").nth(1).unwrap_or_default();
    version.split_whitespace().next().unwrap_or_default()
}

pub fn major(version: &str) -> u32 {
    let digits = version.split(|c: char| !c.is_ascii_digit()).next();
    digits.and_then(|digits| digits.parse().ok()).unwrap_or(0)
}

fn same(one: &Path, other: &Path) -> bool {
    matches!((fs::canonicalize(one), fs::canonicalize(other)), (Ok(a), Ok(b)) if a == b)
}

fn usual_folders() -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut folders: Vec<_> = std::env::split_paths(&path).collect();
    // Where versions are kept side by side.
    for (parent, start, inner) in [
        ("/usr/lib/postgresql", "", "bin"),
        ("/usr", "pgsql-", "bin"),
        ("/opt", "postgresql", "bin"),
        ("/opt/homebrew/opt", "postgresql@", "bin"),
        ("/opt/homebrew/opt", "libpq", "bin"),
        ("/usr/local/opt", "postgresql@", "bin"),
        ("/usr/local/opt", "libpq", "bin"),
        ("/usr/local", "pgsql", "bin"),
        ("/Applications/Postgres.app/Contents/Versions", "", "bin"),
        ("/Library/PostgreSQL", "", "bin"),
    ] {
        let entries = fs::read_dir(parent).into_iter().flatten().flatten();
        let mut fitting: Vec<_> = entries
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(start))
            .map(|entry| entry.path().join(inner))
            .filter(|folder| folder.is_dir())
            .collect();
        fitting.sort();
        folders.extend(fitting);
    }
    folders.extend(["/usr/bin", "/usr/local/bin"].map(PathBuf::from));
    folders
}

/// The command that installs the client programs here.
pub fn install_command() -> Option<String> {
    if cfg!(target_os = "macos") {
        return Some("brew install libpq".into());
    }
    install_command_for(&fs::read_to_string("/etc/os-release").ok()?)
}

fn install_command_for(release: &str) -> Option<String> {
    let value = |name: &str| {
        let line = release.lines().find_map(|line| line.strip_prefix(name))?;
        Some(line.trim_matches('"').to_owned())
    };
    let ids = [value("ID="), value("ID_LIKE=")];
    let ids = ids.iter().flatten().flat_map(|ids| ids.split_whitespace());
    let command = ids.filter_map(|id| match id {
        "arch" => Some("sudo pacman -S postgresql-libs"),
        "debian" | "ubuntu" => Some("sudo apt install postgresql-client"),
        "fedora" | "rhel" | "centos" => Some("sudo dnf install postgresql"),
        "suse" | "opensuse" => Some("sudo zypper install postgresql"),
        "alpine" => Some("sudo apk add postgresql-client"),
        _ => None,
    });
    command.map(str::to_owned).next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_versions() {
        let version_of = |text| (version(text), major(version(text)));
        let debian = version_of("psql (PostgreSQL) 18.1 (Debian 18.1-1)\n");
        assert_eq!(debian, ("18.1", 18));
        assert_eq!(version_of("psql (PostgreSQL) 19beta1\n"), ("19beta1", 19));
        assert_eq!(version_of("something else"), ("", 0));
    }

    #[test]
    fn knows_how_to_install_it() {
        let command = |release: &str| install_command_for(release);
        let cachy = command("NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n");
        assert_eq!(cachy.unwrap(), "sudo pacman -S postgresql-libs");
        let mint = command("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n").unwrap();
        assert_eq!(mint, "sudo apt install postgresql-client");
        assert_eq!(command("ID=nixos\n"), None);
    }
}
