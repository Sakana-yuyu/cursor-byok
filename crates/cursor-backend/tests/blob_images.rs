//! The blob hydration of pasted images, against the Go fill rules.

use cursor_backend::blob_images::{build_prefetched_blob_map, hydrate_selected_image_blobs};
use cursor_proto::agent::v1::selected_image::{BlobIdWithData, DataOrBlobId};
use cursor_proto::agent::v1::{PreFetchedBlob, SelectedContext, SelectedImage, UserMessage};

fn message_with_images(images: Vec<SelectedImage>) -> UserMessage {
    UserMessage {
        selected_context: Some(SelectedContext {
            selected_images: images,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn blob_image(id: &[u8]) -> SelectedImage {
    SelectedImage {
        data_or_blob_id: Some(DataOrBlobId::BlobId(id.to_vec())),
        ..Default::default()
    }
}

#[test]
fn blob_only_images_become_inline_data() {
    let blobs = vec![
        PreFetchedBlob {
            id: b"blob-1".to_vec(),
            value: b"png-bytes".to_vec(),
        },
        PreFetchedBlob {
            id: Vec::new(),
            value: b"skipped".to_vec(),
        },
    ];
    let map = build_prefetched_blob_map(&blobs);
    assert_eq!(map.len(), 1, "the empty id is skipped");
    let mut message = message_with_images(vec![blob_image(b"blob-1")]);
    hydrate_selected_image_blobs(&mut message, &map);
    let image = &message.selected_context.as_ref().unwrap().selected_images[0];
    assert_eq!(
        image.data_or_blob_id,
        Some(DataOrBlobId::Data(b"png-bytes".to_vec()))
    );
}

#[test]
fn images_with_content_are_left_alone() {
    let blobs = vec![PreFetchedBlob {
        id: b"blob-1".to_vec(),
        value: b"png-bytes".to_vec(),
    }];
    let map = build_prefetched_blob_map(&blobs);
    let mut message = message_with_images(vec![
        // Already inline.
        SelectedImage {
            data_or_blob_id: Some(DataOrBlobId::Data(b"already".to_vec())),
            ..Default::default()
        },
        // Already on disk.
        SelectedImage {
            data_or_blob_id: Some(DataOrBlobId::BlobId(b"blob-1".to_vec())),
            path: "/tmp/x.png".into(),
            ..Default::default()
        },
        // Already carries data with the blob.
        SelectedImage {
            data_or_blob_id: Some(DataOrBlobId::BlobIdWithData(BlobIdWithData {
                blob_id: b"blob-1".to_vec(),
                data: b"inline".to_vec(),
            })),
            ..Default::default()
        },
        // Unknown blob id stays a blob.
        blob_image(b"unknown"),
        // Empty blob id stays as it is.
        blob_image(b""),
    ]);
    hydrate_selected_image_blobs(&mut message, &map);
    let images = &message.selected_context.as_ref().unwrap().selected_images;
    assert_eq!(
        images[0].data_or_blob_id,
        Some(DataOrBlobId::Data(b"already".to_vec())),
        "inline data is not overwritten"
    );
    assert_eq!(
        images[1].data_or_blob_id,
        Some(DataOrBlobId::BlobId(b"blob-1".to_vec())),
        "a pathed image is not hydrated"
    );
    assert!(
        matches!(
            images[2].data_or_blob_id,
            Some(DataOrBlobId::BlobIdWithData(_))
        ),
        "blob-with-data is not rewritten to plain data"
    );
    assert_eq!(
        images[3].data_or_blob_id,
        Some(DataOrBlobId::BlobId(b"unknown".to_vec())),
        "a missing blob keeps its id"
    );
    assert_eq!(
        images[4].data_or_blob_id,
        Some(DataOrBlobId::BlobId(Vec::new())),
        "an empty id is untouched"
    );
}

#[test]
fn an_empty_blob_value_does_not_hydrate() {
    let blobs = vec![PreFetchedBlob {
        id: b"blob-1".to_vec(),
        value: Vec::new(),
    }];
    let map = build_prefetched_blob_map(&blobs);
    let mut message = message_with_images(vec![blob_image(b"blob-1")]);
    hydrate_selected_image_blobs(&mut message, &map);
    let image = &message.selected_context.as_ref().unwrap().selected_images[0];
    assert_eq!(
        image.data_or_blob_id,
        Some(DataOrBlobId::BlobId(b"blob-1".to_vec())),
        "Go requires a non-empty blob value"
    );
}
