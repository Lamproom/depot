//! Who may authenticate: polkitd's `a(sa{sv})` identities, resolved to users.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use zbus::OwnedVariant;

/// An identity list as it arrives in `BeginAuthentication`.
pub type Raw = Vec<(String, HashMap<String, OwnedVariant>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    User(u32),
    Group(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub uid: u32,
    pub name: String,
}

/// The users to offer (never empty) and the one to start with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub users: Vec<User>,
    pub selected: usize,
}

/// The system's account database, so tests can bring their own.
pub trait Accounts {
    fn user(&self, uid: u32) -> Option<User>;
    fn members(&self, gid: u32) -> Vec<User>;
}

/// Reads the identities this agent understands and skips the rest
/// (`unix-netgroup`, which polkitd itself expands).
pub fn parse(raw: &Raw) -> Vec<Identity> {
    let id = |details: &HashMap<String, OwnedVariant>, key: &str| {
        details.get(key).and_then(|v| v.downcast_ref::<u32>().ok())
    };
    raw.iter()
        .filter_map(|(kind, details)| match kind.as_str() {
            "unix-user" => id(details, "uid").map(Identity::User),
            "unix-group" => id(details, "gid").map(Identity::Group),
            _ => None,
        })
        .collect()
}

/// Resolves the identities to distinct users, starting on `me` when offered.
pub fn choose(ids: &[Identity], accounts: &impl Accounts, me: u32) -> Option<Choice> {
    let mut users: Vec<User> = vec![];
    for id in ids {
        let found = match *id {
            Identity::User(uid) => accounts.user(uid).into_iter().collect(),
            Identity::Group(gid) => accounts.members(gid),
        };
        for u in found {
            if !users.iter().any(|have| have.uid == u.uid) {
                users.push(u);
            }
        }
    }
    if users.is_empty() {
        return None;
    }
    let selected = users.iter().position(|u| u.uid == me).unwrap_or(0);
    Some(Choice { users, selected })
}

/// `/etc/passwd`, `/etc/group` and whatever else NSS knows.
pub struct System;

/// Calls a `get*_r` function with a buffer that grows until the entry fits.
/// `f` returns the call's error code; `read` runs while the buffer is alive.
fn with_buffer<R>(
    mut f: impl FnMut(*mut libc::c_char, usize) -> libc::c_int,
    read: impl FnOnce() -> Option<R>,
) -> Option<R> {
    let mut buf = vec![0 as libc::c_char; 4096];
    loop {
        match f(buf.as_mut_ptr(), buf.len()) {
            0 => return read(),
            libc::ERANGE if buf.len() < 1 << 20 => buf.resize(buf.len() * 2, 0),
            _ => return None,
        }
    }
}

/// Runs one passwd lookup and copies the entry out.
fn passwd(
    mut lookup: impl FnMut(
        *mut libc::passwd,
        *mut libc::c_char,
        usize,
        *mut *mut libc::passwd,
    ) -> libc::c_int,
) -> Option<User> {
    // SAFETY: passwd is plain data; all zeroes (null pointers) is valid.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let entry: *mut libc::passwd = &mut entry;
    let found = std::cell::Cell::new(std::ptr::null_mut());
    with_buffer(
        |buf, len| {
            let mut out = std::ptr::null_mut();
            let rc = lookup(entry, buf, len, &mut out);
            found.set(out);
            rc
        },
        || {
            if found.get().is_null() {
                return None;
            }
            // SAFETY: the call succeeded, so the entry is filled in and its
            // name points into the buffer, which outlives this closure.
            unsafe {
                Some(User {
                    uid: (*entry).pw_uid,
                    name: CStr::from_ptr((*entry).pw_name).to_str().ok()?.to_owned(),
                })
            }
        },
    )
}

impl Accounts for System {
    fn user(&self, uid: u32) -> Option<User> {
        // SAFETY: every pointer is valid for the call and `len` is the
        // buffer's own length.
        passwd(|entry, buf, len, out| unsafe { libc::getpwuid_r(uid, entry, buf, len, out) })
    }

    fn members(&self, gid: u32) -> Vec<User> {
        // SAFETY: group is plain data; all zeroes (null pointers) is valid.
        let mut entry: libc::group = unsafe { std::mem::zeroed() };
        let entry: *mut libc::group = &mut entry;
        let found = std::cell::Cell::new(std::ptr::null_mut());
        let names: Vec<CString> = with_buffer(
            |buf, len| {
                let mut out = std::ptr::null_mut();
                // SAFETY: as in `user`.
                let rc = unsafe { libc::getgrgid_r(gid, entry, buf, len, &mut out) };
                found.set(out);
                rc
            },
            || {
                if found.get().is_null() {
                    return None;
                }
                let mut names = vec![];
                // SAFETY: the call succeeded, so gr_mem is a null-terminated
                // array of C strings in the buffer, which is still alive.
                unsafe {
                    let mut member = (*entry).gr_mem;
                    while !member.is_null() && !(*member).is_null() {
                        names.push(CStr::from_ptr(*member).to_owned());
                        member = member.add(1);
                    }
                }
                Some(names)
            },
        )
        .unwrap_or_default();
        names
            .iter()
            .filter_map(|name| {
                // SAFETY: as in `user`; `name` is a C string.
                passwd(|entry, buf, len, out| unsafe {
                    libc::getpwnam_r(name.as_ptr(), entry, buf, len, out)
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::Variant;

    struct Fake;

    impl Accounts for Fake {
        fn user(&self, uid: u32) -> Option<User> {
            let name = match uid {
                0 => "root",
                1000 => "ada",
                1001 => "grace",
                _ => return None,
            };
            Some(User {
                uid,
                name: name.into(),
            })
        }

        fn members(&self, gid: u32) -> Vec<User> {
            match gid {
                998 => [1000, 1001].iter().filter_map(|u| self.user(*u)).collect(),
                _ => vec![],
            }
        }
    }

    fn raw(items: &[(&str, &str, Variant<'static>)]) -> Raw {
        items
            .iter()
            .map(|(kind, key, value)| {
                let value = OwnedVariant::try_from(value.try_clone().unwrap()).unwrap();
                (kind.to_string(), HashMap::from([(key.to_string(), value)]))
            })
            .collect()
    }

    #[test]
    fn reads_users_and_groups_and_skips_the_rest() {
        let ids = parse(&raw(&[
            ("unix-user", "uid", Variant::from(1000u32)),
            ("unix-group", "gid", Variant::from(998u32)),
            ("unix-netgroup", "name", Variant::from("ops")),
            // The wrong type and the wrong key are not identities.
            ("unix-user", "uid", Variant::from("0")),
            ("unix-user", "gid", Variant::from(0u32)),
        ]));
        assert_eq!(ids, [Identity::User(1000), Identity::Group(998)]);
    }

    #[test]
    fn starts_on_the_current_user_and_lists_each_user_once() {
        let ids = [
            Identity::User(0),
            Identity::Group(998),
            Identity::User(1000),
        ];
        let c = choose(&ids, &Fake, 1001).unwrap();
        let names: Vec<&str> = c.users.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["root", "ada", "grace"]);
        assert_eq!(c.selected, 2);
        // Not offered: the first one.
        assert_eq!(choose(&ids, &Fake, 4242).unwrap().selected, 0);
    }

    #[test]
    fn nobody_to_authenticate_as_is_not_a_choice() {
        assert_eq!(choose(&[], &Fake, 1000), None);
        let gone = [Identity::User(7), Identity::Group(7)];
        assert_eq!(choose(&gone, &Fake, 1000), None);
    }

    #[test]
    fn the_system_knows_root() {
        assert_eq!(System.user(0).unwrap().name, "root");
        assert_eq!(System.user(u32::MAX - 7), None);
        assert!(System.members(u32::MAX - 7).is_empty());
    }
}
