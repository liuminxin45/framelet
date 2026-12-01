use anyhow::{Context, Result, bail, ensure};
use std::time::{Duration, Instant};
use windows::{
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Security::Cryptography::CryptographicBuffer,
};

pub struct Recognizer {
    engine: OcrEngine,
    max: u32,
    bgra: Vec<u8>,
}

impl Recognizer {
    pub fn new() -> Result<Self> {
        let max = OcrEngine::MaxImageDimension()?;
        let engine = OcrEngine::TryCreateFromUserProfileLanguages()
            .context("Windows OCR unavailable; check the installed profile OCR language")?;
        Ok(Self {
            engine,
            max,
            bgra: Vec::new(),
        })
    }

    pub fn contains(&mut self, rgb: &[u8], width: u32, height: u32, query: &str) -> Result<bool> {
        ensure!(
            width <= self.max && height <= self.max,
            "GIF frame exceeds Windows OCR dimensions ({} px per side); crop the source first",
            self.max
        );
        self.bgra.resize(rgb.len() / 3 * 4, 0);
        for (dst, pixel) in self
            .bgra
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(rgb.as_chunks::<3>().0)
        {
            dst[0] = pixel[2];
            dst[1] = pixel[1];
            dst[2] = pixel[0];
            dst[3] = 255;
        }
        let buffer = CryptographicBuffer::CreateFromByteArray(&self.bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
        )?;
        let operation = self.engine.RecognizeAsync(&bitmap)?;
        let start = Instant::now();
        while operation.Status()?.0 == 0 {
            if start.elapsed() >= Duration::from_secs(3) {
                let _ = operation.Cancel();
                bail!("Windows OCR timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let text = operation.GetResults()?.Text()?.to_string();
        let lower_text = text.to_lowercase();
        let lower_query = query.to_lowercase();
        if lower_text.contains(&lower_query) {
            return Ok(true);
        }
        if !lower_query.chars().any(char::is_whitespace)
            && lower_query.chars().any(|c| !c.is_ascii())
        {
            let compact: String = lower_text.chars().filter(|c| !c.is_whitespace()).collect();
            return Ok(compact.contains(&lower_query));
        }
        Ok(false)
    }
}
