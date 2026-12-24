//! Windows has lists of who may do what instead of modes. Ours name the user,
//! and those who can read everything anyway, as in the user's own folder.

use std::{
    ffi::c_void,
    fs, io,
    mem::size_of,
    os::windows::{
        ffi::OsStrExt as _,
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    },
    path::Path,
    ptr::{null_mut, slice_from_raw_parts},
};

use tempfile::{Builder, TempDir};
use windows_sys::Win32::{
    Foundation::{HANDLE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SetFileSecurityW, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    },
    Storage::FileSystem::CreateDirectoryW,
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

/// Says that only the user, the system, and its administrators get in.
pub(crate) struct OnlyUser {
    descriptor: PSECURITY_DESCRIPTOR,
}

impl Drop for OnlyUser {
    fn drop(&mut self) {
        // SAFETY: Windows made it for us, to be freed this way.
        unsafe { LocalFree(self.descriptor) };
    }
}

impl OnlyUser {
    /// For a folder, and for all that is made in it.
    pub fn folder() -> io::Result<Self> {
        Self::new("OICI", true)
    }

    /// For something that nobody but the user ever needs, such as a pipe.
    pub fn thing() -> io::Result<Self> {
        Self::new("", false)
    }

    fn new(passed_on: &str, with_system: bool) -> io::Result<Self> {
        let user = user()?;
        // P: nothing is taken over from the folder above.
        let mut rules = format!("D:P(A;{passed_on};FA;;;{user})");
        if with_system {
            for who in ["SY", "BA"] {
                rules.push_str(&format!("(A;{passed_on};FA;;;{who})"));
            }
        }
        let rules: Vec<u16> = rules.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        // SAFETY: the text ends with a zero, and the size isn't asked for.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                rules.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Self { descriptor })
    }

    /// Valid for as long as this is.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor,
            bInheritHandle: 0,
        }
    }
}

fn check(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The number of the user, such as `S-1-5-21-…`.
fn user() -> io::Result<String> {
    // SAFETY: every buffer is as large as Windows is told, aligned for what is
    // written to it, and lives until it was read.
    unsafe {
        let mut token: HANDLE = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token as _);
        let token = token.as_raw_handle() as HANDLE;
        let mut buffer = [0_u64; 32];
        let mut size = 0;
        check(GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut size,
        ))?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = null_mut();
        check(ConvertSidToStringSidW(user.User.Sid, &mut text))?;
        let length = (0..).take_while(|ix| *text.add(*ix) != 0).count();
        let name = String::from_utf16_lossy(&*slice_from_raw_parts(text, length));
        LocalFree(text as *mut c_void);
        Ok(name)
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub fn temporary_folder(builder: &mut Builder<'_, '_>, place: &Path) -> io::Result<TempDir> {
    let folder = builder.tempdir_in(place)?;
    let access = OnlyUser::folder()?;
    // SAFETY: the path ends with a zero, and the descriptor is valid.
    check(unsafe {
        SetFileSecurityW(
            wide(folder.path()).as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            access.descriptor,
        )
    })?;
    Ok(folder)
}

pub fn make_folder(path: &Path) -> io::Result<()> {
    if let Some(above) = path.parent() {
        fs::create_dir_all(above)?;
    }
    let access = OnlyUser::folder()?;
    // SAFETY: the path ends with a zero, and the attributes point to a
    // descriptor that lives until the end.
    let made = check(unsafe { CreateDirectoryW(wide(path).as_ptr(), &access.attributes()) });
    match made {
        // Another process was faster.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        made => made,
    }
}

/// Files take over who may open them from their folder, which is a private one.
pub fn open_private(options: &mut fs::OpenOptions, path: &Path) -> io::Result<fs::File> {
    options.open(path)
}

/// Whether nobody but the user, the system, and administrators is named.
#[cfg(test)]
pub fn is_private(path: &Path) -> bool {
    let output = std::process::Command::new("icacls")
        .arg(path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).to_lowercase();
    !["everyone", "authenticated users", "builtin\\users"]
        .iter()
        .any(|who| text.contains(who))
}
