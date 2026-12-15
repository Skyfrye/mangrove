// Ported from Ignition's Accounts.cs, (c) 2026 zro, MIT License
//! Accounts.cs: each account has its own saves and game settings, the way each Xbox profile has
//! its own. The first account ("default") keeps the folder Mangrove always used
//! (`%LOCALAPPDATA%\mangrove\data`), so nothing moves for anyone who played before accounts.
//! Another account keeps its own in `%LOCALAPPDATA%\mangrove\accounts\<id>\data`, and the game
//! starts with it through `LARP_DATA_DIR`. An account's name is in `accounts\<id>\name.txt`, its
//! picture in `accounts\<id>\picture.png`; the account in use is the one line of
//! `%LOCALAPPDATA%\mangrove\account.txt` (options.ini has no such key, and the program's options
//! table is kept as it is).

use std::path::{Path, PathBuf};

use crate::play::launcher::art::{self, Fit};

use super::Package;

pub const DEFAULT_ID: &str = "default";
/// The longest name, in characters.
pub const MAX_NAME: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub dir: PathBuf,
}

impl Account {
    pub fn is_default(&self) -> bool {
        self.id == DEFAULT_ID
    }
    pub fn picture(&self) -> PathBuf {
        self.dir.join("picture.png")
    }
}

/// The accounts' folder.
pub fn accounts_home() -> PathBuf {
    super::home().join("accounts")
}

fn current_file() -> PathBuf {
    super::home().join("account.txt")
}

pub fn valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// The id of the account in use: account.txt's line, when that account exists, else the default.
pub fn current_id() -> String {
    current_id_in(&accounts_home(), &current_file())
}

pub fn current_id_in(home: &Path, file: &Path) -> String {
    let id = std::fs::read_to_string(file).unwrap_or_default().trim().to_owned();
    if id != DEFAULT_ID && valid_id(&id) && home.join(&id).is_dir() { id } else { DEFAULT_ID.to_owned() }
}

pub fn current() -> Account {
    read_in(&accounts_home(), &current_id())
}

fn read_in(home: &Path, id: &str) -> Account {
    let dir = home.join(id);
    let name = std::fs::read_to_string(dir.join("name.txt")).map(|t| t.trim().to_owned()).unwrap_or_default();
    let name = if name.is_empty() { if id == DEFAULT_ID { "Player".to_owned() } else { "Account".to_owned() } } else { name };
    Account { id: id.to_owned(), name, dir }
}

/// Every account, the default one first, then in the order they were made.
pub fn all() -> Vec<Account> {
    all_in(&accounts_home())
}

pub fn all_in(home: &Path) -> Vec<Account> {
    let mut list = vec![read_in(home, DEFAULT_ID)];
    let mut dirs: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            (id != DEFAULT_ID && valid_id(&id)).then(|| (e.metadata().and_then(|m| m.created()).unwrap_or(std::time::UNIX_EPOCH), id))
        })
        .collect();
    dirs.sort();
    list.extend(dirs.into_iter().map(|(_, id)| read_in(home, &id)));
    list
}

/// The save folder the game uses: `normal` (the folder without accounts) for the default account,
/// the account's own for another.
pub fn data_dir(_pkg: &Package, normal: &Path) -> PathBuf {
    data_dir_in(&accounts_home(), &current_id(), normal)
}

pub fn data_dir_in(home: &Path, id: &str, normal: &Path) -> PathBuf {
    if id == DEFAULT_ID { normal.to_owned() } else { home.join(id).join("data") }
}

fn new_id() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mixed = t ^ (u128::from(std::process::id()) << 64) ^ (t << 17);
    format!("{:012x}", mixed & 0xFFFF_FFFF_FFFF)
}

pub fn add(name: &str) -> Result<Account, String> {
    add_in(&accounts_home(), name)
}

pub fn add_in(home: &Path, name: &str) -> Result<Account, String> {
    let mut id = new_id();
    while home.join(&id).exists() {
        id = new_id();
    }
    let mut a = Account { id: id.clone(), name: String::new(), dir: home.join(&id) };
    rename(&mut a, name)?;
    Ok(a)
}

pub fn rename(a: &mut Account, name: &str) -> Result<(), String> {
    let name: String = name.trim().chars().take(MAX_NAME).collect();
    if name.is_empty() {
        return Err("The name is empty.".to_owned());
    }
    std::fs::create_dir_all(&a.dir).map_err(|e| e.to_string())?;
    crate::play::launcher::ini::write_atomic(&a.dir.join("name.txt"), name.as_bytes()).map_err(|e| e.to_string())?;
    a.name = name;
    Ok(())
}

/// Makes the account's picture from an image file (JPEG, PNG and the rest Windows reads): its
/// middle, 256 pixels wide, as a PNG.
pub fn set_picture(a: &Account, file: &Path) -> Result<(), String> {
    let pm = art::load(file, 256, 256, Fit::Cover).ok_or("The picture could not be read.")?;
    std::fs::create_dir_all(&a.dir).map_err(|e| e.to_string())?;
    let part = a.picture().with_extension("png.part");
    pm.save_png(&part).map_err(|e| e.to_string())?;
    std::fs::rename(&part, a.picture()).map_err(|e| e.to_string())
}

pub fn remove_picture(a: &Account) {
    let _ = std::fs::remove_file(a.picture());
}

/// The account in use becomes `id`.
pub fn use_account(id: &str) -> Result<(), String> {
    use_account_in(&current_file(), id)
}

pub fn use_account_in(file: &Path, id: &str) -> Result<(), String> {
    if id != DEFAULT_ID && !valid_id(id) {
        return Err("Not an account.".to_owned());
    }
    if let Some(d) = file.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    crate::play::launcher::ini::write_atomic(file, id.as_bytes()).map_err(|e| e.to_string())
}

/// Moves an account (not the default one) with its saves into `backups\accounts\` and returns where
/// it went; nothing is deleted. The default account takes over if it was the one in use.
pub fn delete(pkg: &Package, a: &Account) -> Result<PathBuf, String> {
    delete_in(&accounts_home(), &current_file(), &pkg.backups_dir(), a)
}

pub fn delete_in(home: &Path, file: &Path, backups: &Path, a: &Account) -> Result<PathBuf, String> {
    if a.is_default() {
        return Err("The first account can't be deleted.".to_owned());
    }
    let stamp = crate::history::utc(std::time::SystemTime::now()).replace([':', '-', 'T', 'Z', ' '], "");
    let to = backups.join("accounts").join(format!("{}-{stamp}", a.id));
    std::fs::create_dir_all(to.parent().unwrap_or(backups)).map_err(|e| e.to_string())?;
    if a.dir.is_dir() {
        std::fs::rename(&a.dir, &to).map_err(|e| e.to_string())?;
    }
    if current_id_in(home, file) == a.id || std::fs::read_to_string(file).is_ok_and(|t| t.trim() == a.id) {
        use_account_in(file, DEFAULT_ID)?;
    }
    Ok(to)
}

/// The environment the game starts with for the account in use: `LARP_DATA_DIR` for another
/// account, nothing for the default one (the program's own choice stands).
pub fn data_env() -> Option<(String, PathBuf)> {
    let id = current_id();
    (id != DEFAULT_ID).then(|| ("LARP_DATA_DIR".to_owned(), accounts_home().join(id).join("data")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_logic::temp;

    #[test]
    fn accounts_add_rename_switch_and_move_away() {
        let root = temp("accounts");
        let (home, file, backups) = (root.join("accounts"), root.join("account.txt"), root.join("backups"));
        assert_eq!(current_id_in(&home, &file), DEFAULT_ID);
        assert_eq!(all_in(&home).len(), 1);
        let mut a = add_in(&home, "  Mandy  ").unwrap();
        assert!(valid_id(&a.id) && a.name == "Mandy");
        rename(&mut a, &"n".repeat(60)).unwrap();
        assert_eq!(a.name.chars().count(), MAX_NAME);
        assert!(rename(&mut a, "  ").is_err());
        use_account_in(&file, &a.id).unwrap();
        assert_eq!(current_id_in(&home, &file), a.id);
        assert_eq!(data_dir_in(&home, &a.id, Path::new("normal")), home.join(&a.id).join("data"));
        assert_eq!(data_dir_in(&home, DEFAULT_ID, Path::new("normal")), Path::new("normal"));
        assert_eq!(all_in(&home).len(), 2);
        std::fs::create_dir_all(a.dir.join("data")).unwrap();
        let to = delete_in(&home, &file, &backups, &a).unwrap();
        assert!(to.join("data").is_dir() && !a.dir.exists());
        assert_eq!(current_id_in(&home, &file), DEFAULT_ID);
        assert!(delete_in(&home, &file, &backups, &read_in(&home, DEFAULT_ID)).is_err());
        assert!(use_account_in(&file, "../x").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
