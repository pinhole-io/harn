use super::{INVALID_IMAGE, validate_images};
use harn_protocol::v1;

fn png(data: Vec<u8>) -> v1::ImageAttachment {
    v1::ImageAttachment {
        data,
        media_type: "image/png".to_string(),
        filename: "image.png".to_string(),
    }
}

#[test]
fn image_validation_rejects_mismatched_data() {
    let err = validate_images(&[png(b"not an image".to_vec())]);
    assert_eq!(err, Err(INVALID_IMAGE));
}

#[test]
fn image_validation_accepts_a_bounded_png() {
    let data = match base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
    ) {
        Ok(data) => data,
        Err(err) => panic!("test image: {err}"),
    };
    let images = match validate_images(&[png(data)]) {
        Ok(images) => images,
        Err(err) => panic!("valid image: {err}"),
    };
    assert_eq!(images.len(), 1);
}

#[test]
fn image_validation_rejects_too_many_images() {
    let images = (0..=super::super::limits::MAX_IMAGE_COUNT)
        .map(|_| png(Vec::new()))
        .collect::<Vec<_>>();
    assert_eq!(validate_images(&images), Err(INVALID_IMAGE));
}

#[test]
fn image_validation_rejects_excess_bytes() {
    let image = png(vec![0; super::super::limits::MAX_IMAGE_BYTES + 1]);
    assert_eq!(validate_images(&[image]), Err(INVALID_IMAGE));
}
