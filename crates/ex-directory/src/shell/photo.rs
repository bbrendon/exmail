//! `Get-UserPhoto`, `Set-UserPhoto` and `Remove-UserPhoto`: the photo of a mailbox, in `ex_store::photo`.
//!
//! A byte array cannot be typed into this shell: `-PictureData` and `-PictureStream` take the path of a file (as
//! `[System.IO.File]::ReadAllBytes` would be given) or the picture as base64 text.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::lookup::{self, Many, Miss, Scope};
use super::{Ctx, Error, Out};
use crate::snapshot::Target;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::photo::{MAX_FILE_BYTES, PhotoError, PhotoSize};

/// `GetPhotoType`: `UserPhoto`, or the header photo of a profile, which needs `ProfilePhotoSupport` (a flight, off).
fn photo_type(b: &Bound) -> Result<(), Error> {
    let Some(t) = b.str("PhotoType").filter(|t| !t.is_empty()) else { return Ok(()) };
    if t.eq_ignore_ascii_case("UserPhoto") {
        Ok(())
    } else if t.eq_ignore_ascii_case("ProfileHeaderPhoto") {
        // `PhotoUploadPipeline`: the profile photo support is off.
        Err(Error::new("Photo type ProfileHeaderPhoto is not yet supported!"))
    } else {
        Err(Error::new(format!("Unsupported photo type: {t}\r\nParameter name: PhotoType")))
    }
}

fn account_of(ctx: &Ctx<'_>, snap: &crate::snapshot::Snapshot, b: &Bound) -> Result<(i64, String), Error> {
    let ident = b.str("Identity").unwrap_or_default();
    match lookup::find_one(ctx, snap, ident, Scope::Mailbox, Miss::Object, Many::Entries)? {
        t @ Target::Account(id) => Ok((id, lookup::identity_of(ctx, snap, t))),
        _ => Err(Error::new(format!("The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.", ctx.env.hostname))),
    }
}

fn failed(e: PhotoError) -> Error {
    Error::new(e.to_string())
}

/// The bytes a `-PictureData` / `-PictureStream` value stands for.
fn picture(text: &str) -> Result<Vec<u8>, Error> {
    let t = text.trim();
    if let Ok(meta) = std::fs::metadata(t)
        && meta.is_file()
    {
        if meta.len() > MAX_FILE_BYTES as u64 {
            return Err(failed(PhotoError::FileTooLarge));
        }
        return std::fs::read(t).map_err(|e| Error::new(format!("Could not read the file '{t}': {e}")));
    }
    if t.len() > MAX_FILE_BYTES / 3 * 4 + 8 {
        return Err(failed(PhotoError::FileTooLarge));
    }
    B64.decode(t).map_err(|_| Error::new(format!("Cannot process argument transformation on parameter 'PictureData'. Cannot convert value \"{}\" to type \"System.Byte[]\".", text.chars().take(40).collect::<String>())))
}

/// `Get-UserPhoto`: the 240x240 picture (the preview with `-Preview`) of the mailbox, else the directory photo; no photo is an error.
pub(crate) async fn get_user_photo(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    photo_type(&b)?;
    let preview = b.bool("Preview") == Some(true);
    let snap = ctx.snapshot().await?;
    let (id, ident) = account_of(ctx, &snap, &b)?;
    let Some((thumbprint, data)) = ctx.store.photo_for_management(id, PhotoSize::Hr240, preview).await? else {
        // `ClientStrings.UserPhotoPreviewNotFound` / `UserPhotoNotFound`: the same text.
        return Err(Error::new("There is no photo stored here."));
    };
    let head: Vec<String> = data.iter().take(4).map(|v| v.to_string()).collect();
    let shown = format!("{{{}{}}}", head.join(", "), if data.len() > 4 { "..." } else { "" });
    Ok(Out::list_of(
        vec![
            Obj::new()
                .with("Identity", Cell::text(ident))
                .with("PictureData", Cell::text(shown))
                .with("Thumbprint", thumbprint.map_or(Cell::Empty, |t| Cell::Int(i64::from(t)))),
        ],
        &["Identity", "PictureData", "Thumbprint"],
    ))
}

/// `Set-UserPhoto`: upload a preview (`-Preview`), save it (`-Save`), cancel it (`-Cancel`), or both of the first two.
pub(crate) async fn set_user_photo(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    photo_type(&b)?;
    let save = b.bool("Save") == Some(true);
    let cancel = b.bool("Cancel") == Some(true);
    let preview = b.bool("Preview") == Some(true);
    let snap = ctx.snapshot().await?;
    let (id, _) = account_of(ctx, &snap, &b)?;
    let mut data = Vec::new();
    if !save && !cancel {
        for name in ["PictureStream", "PictureData"] {
            if let Some(t) = b.str(name) {
                let d = picture(t)?;
                if !d.is_empty() {
                    data = d;
                }
            }
        }
        if data.is_empty() {
            return Err(Error::new("Photo must not be blank."));
        }
    }
    let store = ctx.store;
    if cancel {
        store.photo_clear_preview(id).await?;
    } else if save {
        store.photo_save(id).await.map_err(failed)?;
    } else {
        store.photo_upload_preview(id, data).await.map_err(failed)?;
        if !preview {
            store.photo_save(id).await.map_err(failed)?;
        }
    }
    Ok(Out::none())
}

/// `Remove-UserPhoto`: the photo, its directory copy and the preview go; with `-ClearMailboxPhotoRecord` the thumbprint too.
pub(crate) async fn remove_user_photo(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    photo_type(&b)?;
    let snap = ctx.snapshot().await?;
    let (id, _) = account_of(ctx, &snap, &b)?;
    ctx.store.photo_clear(id, b.bool("ClearMailboxPhotoRecord") == Some(true)).await?;
    ctx.store.photo_clear_preview(id).await?;
    Ok(Out::none())
}
