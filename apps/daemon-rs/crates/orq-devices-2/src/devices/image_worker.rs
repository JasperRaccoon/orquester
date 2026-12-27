//! Port of apps/daemon/src/devices/image-worker.ts: the image worker's body, which `image_pool.rs` starts on a thread of its own.
//! PNG decode, downscale and JPEG encode (`screenshot_image.rs`), and a desktop capture's pixel conversion, off the daemon's
//! event loop.
use super::image_pool::{ImageJob, ImageResult, ImageWorkerReply, ImageWorkerRequest};
use super::screenshot_image::{RgbImage, fit_rgb_screenshot, fit_screenshot, thumbnail_jpeg};
use orq_desktops_x11_1::desktops::automation::pixels::pixels_to_rgb;
use orq_root_5::ts_worker::WorkerPort;

/// Answers every request, in order, until its owner is gone.
pub async fn image_worker(mut port: WorkerPort<ImageWorkerRequest, ImageWorkerReply>) -> rt::Result<()> {
    while let Some(ImageWorkerRequest { id, job }) = port.next().await {
        port.post_message(ImageWorkerReply { id, result: run(job).map_err(|error| error.message().to_owned()) });
    }
    Ok(())
}

fn run(job: ImageJob) -> rt::Result<ImageResult> {
    Ok(match job {
        ImageJob::Thumbnail { image, width } => ImageResult::Thumbnail { data: thumbnail_jpeg(&image, width)? },
        ImageJob::Fit { png, max_base64_chars } => ImageResult::Fit(fit_screenshot(&png, max_base64_chars)?),
        ImageJob::FitPixels { image, max_long_edge, max_base64_chars } => {
            let count = usize::try_from(image.width.saturating_mul(image.height)).unwrap_or(0);
            let data = pixels_to_rgb(&image.pixels, &image.format, count)?.into();
            ImageResult::Fit(fit_rgb_screenshot(&RgbImage { width: image.width, height: image.height, data }, max_long_edge, max_base64_chars)?)
        }
    })
}
