//! The user photo of a mailbox, where Exchange keeps it.
//!
//! The photo is the folder-associated
//! message `IPM.UserPhoto` of the configuration folder (the mailbox root here), with one binary property
//! `UserPhotoHR<size>` (PSETID_Common, `UserPhotoSchema`) per size, largest `HR648x648`, smallest `HR48x48`. An upload first
//! becomes the message `IPM.UserPhoto.Preview` (the preview); saving promotes it, cancelling deletes it, removing deletes the
//! photo and leaves the message `IPM.UserPhoto.DeletedNotification`. The mailbox properties `UserPhotoCacheId` and
//! `UserPhotoPreviewCacheId` hold the thumbprint (the ETag) of the photo and of the preview: here the account settings
//! `user_photo_cache_id` (the one `ex-migrate` writes) and `user_photo_preview_cache_id`. A thumbprint of 0 says "the photo
//! has been deleted". The directory object keeps the 64x64 size as `thumbnailPhoto` (`ADPhotoWriter`): the account setting
//! `ad_thumbnail_photo` (base64; a directory attribute holds 1024 bytes only).
//!
//! The pixel work is `UserPhotoUtilities` + `PhotoEditorUtilities`: Exchange cannot be matched byte for byte (GDI+ encoder),
//! the geometry and the sizes are the same.

use crate::mapi::{NamedPropKey, NewMessage, PropBlob};
use crate::Item;
use crate::model::FolderRole;
use crate::store::Store;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_rules::props::{PropValue, Style};
use ex_rules::wire::{Reader, Writer};
use md5::{Digest, Md5};
use uuid::Uuid;

/// PSETID_Common, the property set of the `UserPhotoSchema` properties.
const PSETID_COMMON: Uuid = Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
/// `PT_BINARY`.
const PT_BINARY: u16 = 0x0102;
pub const CLASS_PHOTO: &str = "IPM.UserPhoto";
pub const CLASS_PREVIEW: &str = "IPM.UserPhoto.Preview";
pub const CLASS_DELETED: &str = "IPM.UserPhoto.DeletedNotification";
/// The mailbox property `UserPhotoCacheId`.
pub const CACHE_ID_KEY: &str = "user_photo_cache_id";
/// The mailbox property `UserPhotoPreviewCacheId`.
pub const PREVIEW_CACHE_ID_KEY: &str = "user_photo_preview_cache_id";
/// The `thumbnailPhoto` of the directory object.
pub const AD_THUMBNAIL_KEY: &str = "ad_thumbnail_photo";
/// Set to `"ad"` while the stored `thumbnailPhoto` was read from AD by the directory sync; a photo written by an upload has
/// no marker and the sync leaves it alone.
pub const AD_THUMBNAIL_SOURCE_KEY: &str = "ad_thumbnail_source";
/// The largest `thumbnailPhoto` the sync takes (AD's own schema limit is 100 KB).
pub const MAX_AD_THUMBNAIL: usize = 100 * 1024;
/// `UserPhotoUtilities.MaxFileSize` (MB).
pub const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
/// `UserPhotoUtilities.MinImageSize`: the shorter side of an upload in pixels (`HR48x48`).
pub const MIN_IMAGE_SIDE: u32 = 48;
/// Bounds that Exchange does not have (it has GDI+): an upload is decoded only up to these.
const MAX_SIDE: u32 = 10_000;
const MAX_PIXELS: u64 = 50_000_000;
/// The JPEG quality of `Image.Save(stream, ImageFormat.Jpeg)` (`PhotoQuality` is a flight, off on premises).
const JPEG_QUALITY: u8 = 75;

/// `UserPhotoSize` of the mailbox, largest first (`MailboxPhotoReader.AllPhotoSizes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoSize {
    Hr648,
    Hr504,
    Hr432,
    Hr360,
    Hr240,
    Hr120,
    Hr96,
    Hr64,
    Hr48,
}

/// All sizes, largest first.
pub const SIZES: [PhotoSize; 9] = [
    PhotoSize::Hr648,
    PhotoSize::Hr504,
    PhotoSize::Hr432,
    PhotoSize::Hr360,
    PhotoSize::Hr240,
    PhotoSize::Hr120,
    PhotoSize::Hr96,
    PhotoSize::Hr64,
    PhotoSize::Hr48,
];

impl PhotoSize {
    /// The enumeration name, which is also the end of the property name.
    pub fn name(self) -> &'static str {
        ["HR648x648", "HR504x504", "HR432x432", "HR360x360", "HR240x240", "HR120x120", "HR96x96", "HR64x64", "HR48x48"][self.index()]
    }

    /// The side of the square.
    pub fn pixels(self) -> u32 {
        [648, 504, 432, 360, 240, 120, 96, 64, 48][self.index()]
    }

    /// The position in [`SIZES`].
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> Option<PhotoSize> {
        SIZES.get(i).copied()
    }

    /// `exact`: the case-sensitive SOAP enumeration, else the case-insensitive query value.
    pub fn parse(s: &str, exact: bool) -> Option<PhotoSize> {
        SIZES.iter().copied().find(|z| if exact { z.name() == s } else { z.name().eq_ignore_ascii_case(s) })
    }

    /// `MailboxPhotoReader.NextSmallerSize`.
    fn next_smaller(self) -> Option<PhotoSize> {
        Self::from_index(self.index() + 1)
    }
}

/// What a photo operation can fail with.
#[derive(Debug, thiserror::Error)]
pub enum PhotoError {
    /// `UserPhotoNotAnImageException`.
    #[error("The file you chose isn't an image. Please choose a different file.")]
    NotAnImage,
    /// `UserPhotoFileTooLargeException`.
    #[error("The photo exceeds the size limit of 20 MB.")]
    FileTooLarge,
    /// `UserPhotoFileTooSmallException`.
    #[error("The photo doesn't the meet minimum size requirement of 0 KB.")]
    FileTooSmall,
    /// `UserPhotoImageTooSmallException`.
    #[error("The photo doesn't meet the minimum resolution requirement of 48 pixels.")]
    ImageTooSmall,
    /// `ObjectNotFoundException` of the reader and the writer, with its text.
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Store(#[from] crate::Error),
}

impl PhotoError {
    /// `UserPhotoProcessingException`: the upload itself is wrong.
    pub fn is_processing(&self) -> bool {
        matches!(self, Self::NotAnImage | Self::FileTooLarge | Self::FileTooSmall | Self::ImageTooSmall)
    }

    /// The .NET type name of the exception.
    pub fn exception_name(&self) -> &'static str {
        match self {
            Self::NotAnImage => "UserPhotoNotAnImageException",
            Self::FileTooLarge => "UserPhotoFileTooLargeException",
            Self::FileTooSmall => "UserPhotoFileTooSmallException",
            Self::ImageTooSmall => "UserPhotoImageTooSmallException",
            Self::NotFound(_) => "ObjectNotFoundException",
            Self::Store(_) => "StoragePermanentException",
        }
    }
}

fn not_found_class(class: &str) -> PhotoError {
    PhotoError::NotFound(format!("No photo with class '{class}' exists."))
}

fn too_many(class: &str) -> PhotoError {
    PhotoError::NotFound(format!("Too many photo items with class '{class}'."))
}

/// `PhotoThumbprinter.Compute`: the first four bytes of the MD5 of the uploaded photo as a little-endian int.
pub fn thumbprint(photo: &[u8]) -> i32 {
    let d = Md5::digest(photo);
    i32::from_le_bytes([d[0], d[1], d[2], d[3]])
}

/// `PhotoThumbprinter.FormatAsETag`.
pub fn format_etag(thumbprint: i32) -> String {
    format!("\"{:08X}\"", thumbprint as u32)
}

/// `PhotoUtilities.IsStreamValidImage` / `ConvertStreamFromBase64`: the bytes when they are an image, else the bytes of a
/// base64 text that is one.
pub fn image_of(b: Vec<u8>) -> Option<Vec<u8>> {
    fn is_image(b: &[u8]) -> bool {
        b.starts_with(&[0xFF, 0xD8]) || b.starts_with(b"\x89PNG") || b.starts_with(b"GIF8") || b.starts_with(b"BM")
    }
    if is_image(&b) {
        return Some(b);
    }
    let text: Vec<u8> = b.iter().copied().filter(|c| !c.is_ascii_whitespace()).collect();
    B64.decode(text).ok().filter(|d| is_image(d))
}

/// `UserPhotoUtilities.GetScaledSize` of `GetImageScaledSize`: the image is scaled until it covers the target.
fn scaled_size(w: u32, h: u32, max: u32) -> (u32, u32) {
    let vertical = if h > max { max as f32 / h as f32 } else { 1.0 };
    let horizontal = if w > max { max as f32 / w as f32 } else { 1.0 };
    let scale = vertical.max(horizontal);
    let up = |n: u32| ((n as f32 * scale) as f64).ceil() as u32;
    (up(w), up(h))
}

/// `UserPhotoUtilities.GetImageCenterCrop`: centered horizontally (0.5), a third from the top vertically (0.35).
fn center_crop(w: u32, h: u32, max: u32) -> (u32, u32, u32, u32) {
    let x = if w > max { ((w - max) as f32 * 0.5) as u32 } else { 0 };
    let y = if h > max { ((h - max) as f32 * 0.35) as u32 } else { 0 };
    (x, y, w.min(max), h.min(max))
}

/// `PhotoEditor.CropAndScale`: every size the picture is big enough for (both sides at least the size), as JPEG.
pub fn crop_and_scale(raw: &[u8]) -> Result<Vec<(PhotoSize, Vec<u8>)>, PhotoError> {
    use image::{ImageReader, Limits, imageops};
    if raw.is_empty() {
        return Err(PhotoError::FileTooSmall);
    }
    if raw.len() > MAX_FILE_BYTES {
        return Err(PhotoError::FileTooLarge);
    }
    let mut reader = ImageReader::new(std::io::Cursor::new(raw)).with_guessed_format().map_err(|_| PhotoError::NotAnImage)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().map_err(|_| PhotoError::NotAnImage)?;
    let (w, h) = (img.width(), img.height());
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(PhotoError::NotAnImage);
    }
    if w.min(h) < MIN_IMAGE_SIDE {
        return Err(PhotoError::ImageTooSmall);
    }
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    for size in SIZES {
        let max = size.pixels();
        // A size the picture is smaller than is not made (`GetScaledAndCroppedImage` answers null).
        if max > w || max > h {
            continue;
        }
        let (sw, sh) = scaled_size(w, h, max);
        let scaled = imageops::resize(&rgb, sw, sh, imageops::FilterType::CatmullRom);
        let (x, y, cw, ch) = center_crop(sw, sh, max);
        let cropped = imageops::crop_imm(&scaled, x, y, cw, ch).to_image();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY)
            .encode_image(&cropped)
            .map_err(|_| PhotoError::NotAnImage)?;
        out.push((size, jpeg));
    }
    Ok(out)
}

/// What the directory sync did with a `thumbnailPhoto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdPhotoSync {
    Unchanged,
    Added,
    Changed,
    Removed,
    /// A photo an upload wrote: not touched.
    Pinned,
}

/// The thumbprint of the mailbox property.
enum Thumb {
    Value(i32),
    /// The value 0.
    Deleted,
    /// No value (`ObjectNotFoundException`).
    Missing,
}

/// What a retrieval found. The handlers of `MailboxPhotoHandler`, `ADPhotoHandler`.
#[derive(Debug, PartialEq, Eq)]
pub enum Served {
    /// Nothing: no photo here (the caller answers its own "no photo").
    NotFound,
    /// The thumbprint says the photo was deleted (`ServePhotoHasBeenDeleted`: 404).
    Deleted,
    /// `ServePhotoNotModified`: the ETag of the request is the photo's.
    NotModified(i32),
    /// The mailbox photo of the size (or the next smaller one).
    Found { thumbprint: i32, data: Vec<u8> },
    /// The directory's `thumbnailPhoto`: no ETag (`ADPhotoEtagGeneration` is a flight, off on premises).
    Directory(Vec<u8>),
}

fn blob(id: u16, bytes: Vec<u8>) -> PropBlob {
    let v = PropValue::Binary(bytes);
    let mut w = Writer::new();
    v.write(&mut w, Style::Nspi);
    PropBlob { tag: (u32::from(id) << 16) | u32::from(PT_BINARY), value: w.into_vec() }
}

fn size_keys() -> Vec<NamedPropKey> {
    SIZES.iter().map(|s| NamedPropKey::Name { guid: PSETID_COMMON, name: format!("UserPhoto{}", s.name()) }).collect()
}

impl Store {
    async fn photo_root(&self, aid: i64) -> crate::Result<i64> {
        Ok(self.folder_by_role(aid, FolderRole::Root).await?.id)
    }

    /// The messages of the class (`UserPhotoEnumerator`: an exact, case-insensitive match).
    async fn photo_items(&self, aid: i64, class: &str) -> crate::Result<Vec<Item>> {
        let root = self.photo_root(aid).await?;
        Ok(self.items_filtered(aid, root, Some(true)).await?.into_iter().filter(|i| i.item_class.eq_ignore_ascii_case(class)).collect())
    }

    /// `FindPhotoItem`: exactly one message of the class.
    async fn photo_item(&self, aid: i64, class: &str) -> Result<crate::Item, PhotoError> {
        let mut items = self.photo_items(aid, class).await?;
        match items.len() {
            0 => Err(not_found_class(class)),
            1 => Ok(items.remove(0)),
            _ => Err(too_many(class)),
        }
    }

    /// The valid pictures of the sizes of one photo message (`None`: no property or not an image).
    async fn photo_sizes(&self, aid: i64, item_id: i64) -> crate::Result<Vec<Option<Vec<u8>>>> {
        let overlay = self.item_overlay(aid, item_id).await?;
        let ids = self.named_property_ids(aid, &size_keys(), false).await?;
        Ok(ids
            .iter()
            .map(|id| {
                let id = (*id)?;
                let b = overlay.iter().find(|b| (b.tag >> 16) as u16 == id && (b.tag & 0xFFFF) as u16 == PT_BINARY)?;
                match PropValue::read(&mut Reader::new(&b.value), PT_BINARY, Style::Nspi).ok()? {
                    PropValue::Binary(v) => image_of(v),
                    _ => None,
                }
            })
            .collect())
    }

    /// `ReadBestMatchPhoto`: the size asked for, else each smaller one.
    fn best_match(sizes: &[Option<Vec<u8>>], size: PhotoSize) -> Option<Vec<u8>> {
        let mut at = Some(size);
        while let Some(s) = at {
            if let Some(Some(d)) = sizes.get(s.index()) {
                return Some(d.clone());
            }
            at = s.next_smaller();
        }
        None
    }

    async fn photo_cache_id(&self, aid: i64, key: &str) -> crate::Result<Option<i32>> {
        Ok(self.get_config(aid, key).await?.and_then(|v| v.as_i64()).and_then(|v| i32::try_from(v).ok()))
    }

    /// `MailboxPhotoReader.ReadThumbprintInternal`: `Ok(None)` is "no thumbprint", `Err(Deleted)` is the value 0.
    // The mailbox of a migration that did not carry the cache id has no thumbprint: the actual photo's is computed from its
    // largest picture (the same one for every size, as in Exchange).
    async fn photo_thumbprint_of(&self, aid: i64, preview: bool) -> crate::Result<Thumb> {
        let key = if preview { PREVIEW_CACHE_ID_KEY } else { CACHE_ID_KEY };
        match self.photo_cache_id(aid, key).await? {
            Some(0) => Ok(Thumb::Deleted),
            Some(t) => Ok(Thumb::Value(t)),
            None if !preview => {
                let Some(item) = self.photo_items(aid, CLASS_PHOTO).await?.into_iter().next() else { return Ok(Thumb::Missing) };
                let sizes = self.photo_sizes(aid, item.id).await?;
                Ok(sizes.iter().flatten().next().map_or(Thumb::Missing, |d| Thumb::Value(thumbprint(d))))
            }
            None => Ok(Thumb::Missing),
        }
    }

    /// The thumbprint (the ETag) of the photo or of the preview, `None` when there is none or the photo was deleted.
    pub async fn photo_thumbprint(&self, aid: i64, preview: bool) -> crate::Result<Option<i32>> {
        Ok(match self.photo_thumbprint_of(aid, preview).await? {
            Thumb::Value(t) => Some(t),
            _ => None,
        })
    }

    /// The `thumbnailPhoto` of the directory object.
    pub async fn photo_ad_thumbnail(&self, aid: i64) -> crate::Result<Option<Vec<u8>>> {
        let v = self.get_config(aid, AD_THUMBNAIL_KEY).await?;
        Ok(v.as_ref().and_then(|v| v.as_str()).and_then(|s| B64.decode(s).ok()).filter(|d| !d.is_empty()))
    }

    /// `ADPhotoWriter.Write`: an empty photo clears the attribute.
    pub async fn photo_set_ad_thumbnail(&self, aid: i64, photo: Option<&[u8]>) -> crate::Result<()> {
        // A write of ours (an upload or a removal) takes the photo away from the directory sync.
        self.set_config(aid, AD_THUMBNAIL_SOURCE_KEY, None).await?;
        self.write_ad_thumbnail(aid, photo).await
    }

    async fn write_ad_thumbnail(&self, aid: i64, photo: Option<&[u8]>) -> crate::Result<()> {
        match photo.filter(|p| !p.is_empty()) {
            Some(p) => self.set_config(aid, AD_THUMBNAIL_KEY, Some(&serde_json::Value::String(B64.encode(p)))).await,
            None => self.set_config(aid, AD_THUMBNAIL_KEY, None).await,
        }
    }

    /// The directory sync of `thumbnailPhoto` (`ad`: what AD holds now, `None` when the user has none). A photo that an
    /// upload wrote is never replaced; one the sync wrote follows AD. With `dry` nothing is written.
    pub async fn photo_sync_ad_thumbnail(&self, aid: i64, ad: Option<&[u8]>, dry: bool) -> crate::Result<AdPhotoSync> {
        let have = self.photo_ad_thumbnail(aid).await?;
        let ours = self.get_config(aid, AD_THUMBNAIL_SOURCE_KEY).await?.is_some_and(|v| v.as_str() == Some("ad"));
        if have.is_some() && !ours {
            return Ok(if ad.is_some() { AdPhotoSync::Pinned } else { AdPhotoSync::Unchanged });
        }
        let out = match (ad, have.as_deref()) {
            (Some(a), Some(h)) if a == h => return Ok(AdPhotoSync::Unchanged),
            (Some(_), Some(_)) => AdPhotoSync::Changed,
            (Some(_), None) => AdPhotoSync::Added,
            (None, Some(_)) => AdPhotoSync::Removed,
            (None, None) => return Ok(AdPhotoSync::Unchanged),
        };
        if !dry {
            self.write_ad_thumbnail(aid, ad).await?;
            let marker = ad.map(|_| serde_json::Value::String("ad".into()));
            self.set_config(aid, AD_THUMBNAIL_SOURCE_KEY, marker.as_ref()).await?;
        }
        Ok(out)
    }

    /// `MailboxPhotoHandler.RetrieveInternal` then `ADPhotoHandler`: what to answer for `size`. `etag` is the request's
    /// `If-None-Match`.
    // The thumbprint is read first (`ThumbprintMatchesETag` is an ordinal-ignore-case comparison of the whole header
    // value), then the photo: the picture of the size or the next smaller one.
    pub async fn photo_retrieve(&self, aid: i64, size: PhotoSize, preview: bool, etag: Option<&str>) -> crate::Result<Served> {
        match self.photo_thumbprint_of(aid, preview).await? {
            Thumb::Deleted => return Ok(Served::Deleted),
            Thumb::Value(t) => {
                if etag.is_some_and(|e| format_etag(t).eq_ignore_ascii_case(e)) {
                    return Ok(Served::NotModified(t));
                }
                let class = if preview { CLASS_PREVIEW } else { CLASS_PHOTO };
                let mut items = self.photo_items(aid, class).await?;
                if items.len() == 1 {
                    let sizes = self.photo_sizes(aid, items.remove(0).id).await?;
                    if let Some(data) = Self::best_match(&sizes, size) {
                        return Ok(Served::Found { thumbprint: t, data });
                    }
                }
            }
            Thumb::Missing => {}
        }
        Ok(match self.photo_ad_thumbnail(aid).await? {
            Some(d) => Served::Directory(d),
            None => Served::NotFound,
        })
    }

    /// `MailboxPhotoUploadHandler.RetrieveInternal` of the management pipeline (`Get-UserPhoto`): the mailbox picture, else the
    /// directory's. `Ok(None)` is the 404.
    pub async fn photo_for_management(&self, aid: i64, size: PhotoSize, preview: bool) -> crate::Result<Option<(Option<i32>, Vec<u8>)>> {
        let class = if preview { CLASS_PREVIEW } else { CLASS_PHOTO };
        let items = self.photo_items(aid, class).await?;
        if items.len() == 1 {
            let sizes = self.photo_sizes(aid, items[0].id).await?;
            if let Some(data) = Self::best_match(&sizes, size) {
                return Ok(Some((self.photo_thumbprint(aid, preview).await?, data)));
            }
        }
        if preview {
            return Ok(None);
        }
        Ok(self.photo_ad_thumbnail(aid).await?.map(|d| (None, d)))
    }

    async fn photo_delete_all(&self, aid: i64, class: &str) -> crate::Result<()> {
        for item in self.photo_items(aid, class).await? {
            self.delete_message(aid, item.id).await?;
        }
        Ok(())
    }

    /// `PreviewPhotoUploadHandler.UploadPreview` + `MailboxPhotoWriter.UploadPreview`: the thumbprint of the upload is computed,
    /// the sizes are made, the old previews are deleted and the new one is created.
    pub async fn photo_upload_preview(&self, aid: i64, raw: Vec<u8>) -> Result<(), PhotoError> {
        if raw.is_empty() {
            return Ok(());
        }
        let print = thumbprint(&raw);
        let photos = tokio::task::spawn_blocking(move || crop_and_scale(&raw)).await.map_err(|_| PhotoError::NotAnImage)??;
        if photos.is_empty() {
            return Ok(());
        }
        self.photo_delete_all(aid, CLASS_PREVIEW).await?;
        let ids = self.named_property_ids(aid, &size_keys(), true).await?;
        let overlay: Vec<PropBlob> = photos
            .into_iter()
            .filter_map(|(size, data)| ids[size.index()].map(|id| blob(id, data)))
            .collect();
        let root = self.photo_root(aid).await?;
        self.create_message(aid, root, NewMessage { item_class: CLASS_PREVIEW.into(), associated: true, overlay, ..Default::default() }).await?;
        self.set_config(aid, PREVIEW_CACHE_ID_KEY, Some(&serde_json::json!(print))).await?;
        Ok(())
    }

    /// `PreviewPhotoUploadHandler.LoadPreview`: every size of the preview (a missing one is the next smaller) and its thumbprint.
    pub async fn photo_load_preview(&self, aid: i64) -> Result<(i32, Vec<(PhotoSize, Vec<u8>)>), PhotoError> {
        let item = self.photo_item(aid, CLASS_PREVIEW).await?;
        let sizes = self.photo_sizes(aid, item.id).await?;
        let all: Vec<(PhotoSize, Vec<u8>)> = SIZES.iter().filter_map(|s| Self::best_match(&sizes, *s).map(|d| (*s, d))).collect();
        match self.photo_cache_id(aid, PREVIEW_CACHE_ID_KEY).await? {
            Some(0) => Err(PhotoError::NotFound("Photo has been deleted.".into())),
            Some(t) => Ok((t, all)),
            None => Err(PhotoError::NotFound("Thumbprint not found.  Preview? True".into())),
        }
    }

    /// The save of the upload pipeline: `PreviewPhotoUploadHandler.LoadPreview`, `ADPhotoUploadHandler.SavePhotoToAD` (the
    /// `HR64x64` picture becomes the `thumbnailPhoto`), `MailboxPhotoWriter.Save` (the preview becomes the photo).
    pub async fn photo_save(&self, aid: i64) -> Result<(), PhotoError> {
        let (print, all) = self.photo_load_preview(aid).await?;
        if let Some((_, d)) = all.iter().find(|(s, _)| *s == PhotoSize::Hr64) {
            self.photo_set_ad_thumbnail(aid, Some(d)).await?;
        }
        // `MailboxPhotoWriter.Save`: the preview item and its thumbprint again, then the photo is replaced by a clone.
        let preview = self.photo_item(aid, CLASS_PREVIEW).await?;
        let overlay = self.item_overlay(aid, preview.id).await?;
        self.photo_delete_all(aid, CLASS_PHOTO).await?;
        let root = self.photo_root(aid).await?;
        self.create_message(aid, root, NewMessage { item_class: CLASS_PHOTO.into(), associated: true, overlay, ..Default::default() }).await?;
        self.delete_message(aid, preview.id).await?;
        self.set_config(aid, CACHE_ID_KEY, Some(&serde_json::json!(print))).await?;
        Ok(())
    }

    /// `MailboxPhotoWriter.Clear` with `ADPhotoUploadHandler.ClearPhotoFromAD`: the photo is deleted, its thumbprint is 0 (or
    /// gone with `clear_record`), one `IPM.UserPhoto.DeletedNotification` message is there, the `thumbnailPhoto` is cleared.
    pub async fn photo_clear(&self, aid: i64, clear_record: bool) -> crate::Result<()> {
        self.photo_set_ad_thumbnail(aid, None).await?;
        self.photo_delete_all(aid, CLASS_PHOTO).await?;
        if clear_record {
            self.set_config(aid, CACHE_ID_KEY, None).await?;
        } else {
            self.set_config(aid, CACHE_ID_KEY, Some(&serde_json::json!(0))).await?;
        }
        self.photo_delete_all(aid, CLASS_DELETED).await?;
        let root = self.photo_root(aid).await?;
        self.create_message(aid, root, NewMessage { item_class: CLASS_DELETED.into(), associated: true, ..Default::default() }).await?;
        Ok(())
    }

    /// `MailboxPhotoWriter.ClearPreview`: the cancel of an upload.
    pub async fn photo_clear_preview(&self, aid: i64) -> crate::Result<()> {
        self.photo_delete_all(aid, CLASS_PREVIEW).await?;
        self.set_config(aid, PREVIEW_CACHE_ID_KEY, None).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_is_the_md5_prefix_in_upper_hex() {
        // MD5("") = d41d8cd98f00b204...: bytes d4 1d 8c d9 read as a little-endian int.
        assert_eq!(format_etag(thumbprint(b"")), "\"D98C1DD4\"");
        assert_eq!(format_etag(-1), "\"FFFFFFFF\"");
    }

    #[test]
    fn scaling_covers_the_square_and_crops_the_overhang() {
        // 400x200 into 96: the height decides (96/200), 192x96 is cut to 96 wide, centered.
        assert_eq!(scaled_size(400, 200, 96), (192, 96));
        assert_eq!(center_crop(192, 96, 96), (48, 0, 96, 96));
        // 200x400: 96 wide, 192 high, the crop starts at 35 % of the overhang.
        assert_eq!(scaled_size(200, 400, 96), (96, 192));
        assert_eq!(center_crop(96, 192, 96), (0, 33, 96, 96));
        // Already the size: nothing to do.
        assert_eq!(scaled_size(96, 96, 96), (96, 96));
    }

    #[test]
    fn sizes_are_smaller_one_by_one() {
        assert_eq!(PhotoSize::Hr648.next_smaller(), Some(PhotoSize::Hr504));
        assert_eq!(PhotoSize::Hr48.next_smaller(), None);
        assert_eq!(PhotoSize::parse("hr96x96", false), Some(PhotoSize::Hr96));
        assert_eq!(PhotoSize::parse("hr96x96", true), None);
    }

    #[test]
    fn editor_checks_the_upload() {
        assert!(matches!(crop_and_scale(b""), Err(PhotoError::FileTooSmall)));
        assert!(matches!(crop_and_scale(b"not an image"), Err(PhotoError::NotAnImage)));
        let png = |w, h| {
            let mut out = Vec::new();
            let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30]));
            image::write_buffer_with_format(&mut std::io::Cursor::new(&mut out), &img, w, h, image::ExtendedColorType::Rgb8, image::ImageFormat::Png).unwrap();
            out
        };
        assert!(matches!(crop_and_scale(&png(40, 300)), Err(PhotoError::ImageTooSmall)));
        let sizes: Vec<PhotoSize> = crop_and_scale(&png(130, 100)).unwrap().into_iter().map(|(s, _)| s).collect();
        assert_eq!(sizes, vec![PhotoSize::Hr96, PhotoSize::Hr64, PhotoSize::Hr48]);
        let all = crop_and_scale(&png(700, 700)).unwrap();
        assert_eq!(all.len(), 9);
        let jpeg = image::load_from_memory(&all[6].1).unwrap();
        assert_eq!((jpeg.width(), jpeg.height()), (96, 96));
    }
}
