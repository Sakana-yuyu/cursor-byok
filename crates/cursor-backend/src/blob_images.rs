//! How pasted images that travel as blobs get their data back (Go
//! `backend/forwarder/blob_images.go`).
//!
//! Cursor's paste-as-blob protocol puts the bytes in the run request's
//! `pre_fetched_blobs` and only the id in the selected image; without the
//! hydration the image would be dropped from the prompt silently.

use std::collections::HashMap;

use cursor_proto::agent::v1::selected_image::DataOrBlobId;
use cursor_proto::agent::v1::{PreFetchedBlob, UserMessage};

/// The blob id → bytes index of a run request's prefetched blobs (Go
/// `buildPrefetchedBlobMap`). Ids are byte strings on the wire; entries
/// with an empty id are skipped.
pub fn build_prefetched_blob_map(blobs: &[PreFetchedBlob]) -> HashMap<Vec<u8>, Vec<u8>> {
    let mut map = HashMap::with_capacity(blobs.len());
    for blob in blobs {
        if blob.id.is_empty() {
            continue;
        }
        map.insert(blob.id.clone(), blob.value.clone());
    }
    map
}

/// Fills every selected image that carries only a blob id with the
/// prefetched bytes, as inline data (Go `hydrateSelectedImageBlobs`).
/// Images that already have content — inline data, a blob with data, or
/// a disk path — are left alone.
pub fn hydrate_selected_image_blobs(
    user_message: &mut UserMessage,
    blob_map: &HashMap<Vec<u8>, Vec<u8>>,
) {
    let Some(selected_context) = user_message.selected_context.as_mut() else {
        return;
    };
    for image in &mut selected_context.selected_images {
        let has_data = matches!(
            image.data_or_blob_id.as_ref(),
            Some(DataOrBlobId::Data(data)) if !data.is_empty()
        );
        if has_data || !image.path.trim().is_empty() {
            continue;
        }
        let has_blob_with_data = matches!(
            image.data_or_blob_id.as_ref(),
            Some(DataOrBlobId::BlobIdWithData(with_data)) if !with_data.data.is_empty()
        );
        if has_blob_with_data {
            continue;
        }
        let Some(DataOrBlobId::BlobId(blob_id)) = image.data_or_blob_id.as_ref() else {
            continue;
        };
        if blob_id.is_empty() {
            continue;
        }
        let Some(data) = blob_map.get(blob_id).filter(|data| !data.is_empty()) else {
            continue;
        };
        image.data_or_blob_id = Some(DataOrBlobId::Data(data.clone()));
    }
}
