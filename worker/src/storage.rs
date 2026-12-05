use aws_sdk_s3::{
    config::{BehaviorVersion, Credentials, Region},
    primitives::ByteStream,
    Client,
};
use tokio::runtime::Runtime;

type BoxErr = Box<dyn std::error::Error>;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// A synchronous face on top of the async S3 client.
pub struct Store {
    rt: Runtime,
    client: Client,
}

impl Store {
    pub fn from_env() -> Result<Store, BoxErr> {
        let conf = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1")) // required by the SDK, ignored by RustFS
            .endpoint_url(env_or("S3_ENDPOINT", "http://127.0.0.1:9000"))
            .credentials_provider(Credentials::new(
                env_or("S3_ACCESS_KEY", "rustfsadmin"),
                env_or("S3_SECRET_KEY", "rustfsadmin"),
                None,
                None,
                "static",
            ))
            .force_path_style(true) // http://host:9000/bucket/key, not bucket.host
            .build();
        Ok(Store { rt: Runtime::new()?, client: Client::from_conf(conf) })
    }

    pub fn put(&self, bucket: &str, key: &str, bytes: Vec<u8>) -> Result<(), BoxErr> {
        self.rt.block_on(
            self.client
                .put_object()
                .bucket(bucket)
                .key(key)
                .body(ByteStream::from(bytes))
                .content_type("image/png")
                .send(),
        )?;
        Ok(())
    }

    pub fn get(&self, bucket: &str, key: &str) -> Result<Vec<u8>, BoxErr> {
        self.rt.block_on(async {
            let out = self.client.get_object().bucket(bucket).key(key).send().await?;
            let data = out.body.collect().await?;
            Ok::<_, BoxErr>(data.into_bytes().to_vec())
        })
    }
}

/// Encode RGBA pixels as PNG bytes in memory.
pub fn encode_png(pixels: &[u8], w: u32, h: u32) -> Result<Vec<u8>, image::ImageError> {
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};
    let mut buf = Vec::new();
    PngEncoder::new(&mut buf).write_image(pixels, w, h, ExtendedColorType::Rgba8)?;
    Ok(buf)
}
