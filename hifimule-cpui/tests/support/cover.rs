/// A 300 px JPEG that differs from one id to the next, with enough detail to cost what a real
/// cover does to decode and to draw.
pub fn cover(id: &str) -> Vec<u8> {
    let seed = id.bytes().fold(7_u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    let [r, g, b, k] = seed.wrapping_mul(2_654_435_761).to_le_bytes();
    let image = image::RgbImage::from_fn(300, 300, |x, y| {
        let wave = ((x as f32 / f32::from(8 + k % 24)).sin()
            + (y as f32 / f32::from(8 + g % 24)).cos())
            * 40.0;
        let shade = |base: u8, along: u32| {
            (f32::from(base) * 0.6 + along as f32 * 0.25 + wave).clamp(0.0, 255.0) as u8
        };
        image::Rgb([shade(r, x), shade(g, y), shade(b, x + y)])
    });
    let mut jpeg = std::io::Cursor::new(Vec::new());
    image.write_to(&mut jpeg, image::ImageFormat::Jpeg).unwrap();
    jpeg.into_inner()
}
