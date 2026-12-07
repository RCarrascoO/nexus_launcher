use std::path::Path;

use slint::{Rgb8Pixel, SharedPixelBuffer};

pub const BG_WIDTH: u32 = 320;
pub const BG_HEIGHT: u32 = 180;

const STAR_COUNT: usize = 96;

#[derive(Clone, Copy)]
struct Star {
    x: u16,
    y: u16,
    phase: f32,
    speed: f32,
    brightness: f32,
    color: [f32; 3],
    cross: bool,
}

pub struct CosmicBg {
    pixels: SharedPixelBuffer<Rgb8Pixel>,
    stars: [Star; STAR_COUNT],
    frame: u32,
}

impl CosmicBg {
    pub fn new() -> Self {
        let mut seed = 0x9e37_79b9_u32;
        let stars = std::array::from_fn(|_| {
            let x = (next_random(&mut seed) % BG_WIDTH) as u16;
            let y = (next_random(&mut seed) % BG_HEIGHT) as u16;
            let phase = (next_random(&mut seed) as f32 / u32::MAX as f32) * 6.283_185_5;
            let speed = 0.008 + (next_random(&mut seed) % 1000) as f32 * 0.000_012;
            let brightness = 0.48 + (next_random(&mut seed) % 1000) as f32 * 0.000_52;
            let color = match next_random(&mut seed) % 3 {
                0 => [0.95, 0.97, 1.0],
                1 => [0.48, 0.86, 1.0],
                _ => [0.68, 0.82, 1.0],
            };
            let cross = next_random(&mut seed) % 7 == 0;
            Star {
                x,
                y,
                phase,
                speed,
                brightness,
                color,
                cross,
            }
        });

        Self {
            pixels: SharedPixelBuffer::new(BG_WIDTH, BG_HEIGHT),
            stars,
            frame: 0,
        }
    }

    pub fn next_frame(&mut self, dark_mode: bool) -> slint::Image {
        self.render(dark_mode);
        slint::Image::from_rgb8(self.pixels.clone())
    }

    pub fn export_preview_ppm(&mut self, dark_mode: bool, path: &Path) -> Result<(), String> {
        self.render(dark_mode);
        let mut ppm = Vec::with_capacity(16 + (BG_WIDTH * BG_HEIGHT * 3) as usize);
        ppm.extend_from_slice(format!("P6\n{} {}\n255\n", BG_WIDTH, BG_HEIGHT).as_bytes());
        for pixel in self.pixels.as_slice() {
            ppm.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
        }
        std::fs::write(path, ppm).map_err(|error| format!("could not write PPM preview: {error}"))
    }

    fn render(&mut self, dark_mode: bool) {
        let time = self.frame as f32 * 0.016;
        let (base, nebula_scale) = if dark_mode {
            ([5.0, 9.0, 18.0], 1.0)
        } else {
            ([16.0, 26.0, 44.0], 0.72)
        };
        let ray_angles = std::array::from_fn::<_, 9, _>(|index| {
            let i = index as f32;
            let angle = i * 0.698 + (i * 1.71).sin() * 0.11 + time * (0.025 + i * 0.0017);
            (angle.cos(), angle.sin(), 0.72 + (i * 2.3).sin() * 0.22)
        });
        let cx = BG_WIDTH as f32 * 0.5;
        let cy = BG_HEIGHT as f32 * 0.5;
        let pixels = self.pixels.make_mut_slice();

        for y in 0..BG_HEIGHT as usize {
            let py = y as f32 - cy;
            for x in 0..BG_WIDTH as usize {
                let px = x as f32 - cx;
                let r2 = px * px + py * py;
                let r = r2.sqrt();
                let nx = px / BG_WIDTH as f32;
                let ny = py / BG_HEIGHT as f32;

                let cloud_a = (nx * 26.0 + (ny * 19.0 + time * 0.08).sin() * 1.7).sin();
                let cloud_b = (ny * 34.0 - (nx * 17.0 - time * 0.06).cos() * 1.3).cos();
                let cloud_c = ((nx + ny) * 55.0 + time * 0.035).sin();
                let cloud = ((cloud_a * 0.43 + cloud_b * 0.37 + cloud_c * 0.20 + 1.0) * 0.5)
                    .powi(2)
                    * nebula_scale;

                let mut color = [
                    base[0] + cloud * 10.0,
                    base[1] + cloud * 22.0,
                    base[2] + cloud * 52.0,
                ];
                let nebula_band = ((nx * 8.0 + ny * 3.0 + (ny * 12.0).sin() * 0.3).sin() * 0.5
                    + 0.5)
                    * cloud
                    * 0.24;
                add_color(&mut color, [22.0, 62.0, 132.0], nebula_band);

                for &(dx, dy, strength) in &ray_angles {
                    let along = px * dx + py * dy;
                    if along > 0.0 {
                        let across = px * dy - py * dx;
                        let width = 2.8 + along * 0.035;
                        let beam = strength * (1.0 / (1.0 + across * across / (width * width)))
                            / (1.0 + along * 0.012);
                        add_color(&mut color, [32.0, 108.0, 214.0], beam * 0.58);
                        add_color(&mut color, [84.0, 200.0, 255.0], beam * 0.18);
                    }
                }

                let sphere_radius = 24.0;
                let sphere_distance = r;
                if sphere_distance < 34.0 {
                    let halo = (1.0 - ((sphere_distance - sphere_radius) / 10.0).abs()).max(0.0);
                    add_color(
                        &mut color,
                        [43.0, 127.0, 255.0],
                        halo * (0.20 + (time * 1.2).sin().abs() * 0.08),
                    );
                }

                if sphere_distance < sphere_radius {
                    let ux = px / sphere_radius;
                    let uy = py / sphere_radius;
                    let depth = (1.0 - r2 / (sphere_radius * sphere_radius)).max(0.0).sqrt();
                    let edge_light = (1.0 - (sphere_radius - sphere_distance) / 3.0).max(0.0);
                    let facet_wave = ((ux * 4.0 + uy * 2.2 + time * 0.18).sin()
                        * (uy * 3.2 - ux * 1.7 - time * 0.13).cos())
                        * 0.5
                        + 0.5;
                    let crack = ((ux * 8.0 + uy * 2.0 + time * 0.12).sin()
                        - (uy * 8.0 - ux * 2.0 - time * 0.1).sin())
                    .abs();
                    let crack_glow = (1.0 - crack * 10.0).max(0.0) * (1.0 - depth) * 0.2;
                    let core = (1.0 - sphere_distance / sphere_radius).powf(1.7);
                    let sphere = [
                        40.0 + depth * 155.0 + core * 50.0 + facet_wave * 10.0,
                        110.0 + depth * 126.0 + core * 35.0 + facet_wave * 16.0,
                        190.0 + depth * 65.0 + core * 30.0 + facet_wave * 22.0,
                    ];
                    let alpha = (0.72 + depth * 0.24).min(1.0);
                    color[0] = color[0] * (1.0 - alpha) + sphere[0] * alpha;
                    color[1] = color[1] * (1.0 - alpha) + sphere[1] * alpha;
                    color[2] = color[2] * (1.0 - alpha) + sphere[2] * alpha;
                    add_color(&mut color, [240.0, 254.0, 255.0], core * 0.22 + crack_glow);
                    add_color(&mut color, [88.0, 230.0, 255.0], edge_light * 0.21);
                    if sphere_distance > 22.5 {
                        add_color(&mut color, [170.0, 239.0, 255.0], 0.28);
                    }
                }

                let equator_dist = (py - (px * 0.035 + (px * 0.08 + time).sin() * 1.1)).abs();
                let reach = (1.0 - ((px.abs() - 13.0) / 150.0).max(0.0)).max(0.0);
                let plasma = (1.0 - equator_dist / (1.4 + (px * 0.045 + time).sin().abs()))
                    .max(0.0)
                    * reach
                    * (0.55 + (time * 1.4 + px * 0.018).sin().abs() * 0.3);
                if plasma > 0.0 {
                    add_color(&mut color, [59.0, 187.0, 255.0], plasma * 0.52);
                    add_color(&mut color, [125.0, 68.0, 163.0], plasma * 0.10);
                }

                let bayer = BAYER_4X4[(y & 3) * 4 + (x & 3)];
                pixels[y * BG_WIDTH as usize + x] = Rgb8Pixel {
                    r: quantize(color[0], bayer),
                    g: quantize(color[1], bayer),
                    b: quantize(color[2], bayer),
                };
            }
        }

        self.draw_stars(time);
        self.frame = self.frame.wrapping_add(1);
    }

    fn draw_stars(&mut self, time: f32) {
        let pixels = self.pixels.make_mut_slice();
        for star in &self.stars {
            let twinkle = 0.68 + (time * star.speed * 60.0 + star.phase).sin().abs() * 0.32;
            let intensity = star.brightness * twinkle;
            add_pixel(
                pixels,
                star.x as usize,
                star.y as usize,
                star.color,
                intensity,
            );
            if star.cross && intensity > 0.78 {
                let x = star.x as usize;
                let y = star.y as usize;
                if x > 0 {
                    add_pixel(pixels, x - 1, y, star.color, intensity * 0.28);
                }
                if x + 1 < BG_WIDTH as usize {
                    add_pixel(pixels, x + 1, y, star.color, intensity * 0.28);
                }
                if y > 0 {
                    add_pixel(pixels, x, y - 1, star.color, intensity * 0.28);
                }
                if y + 1 < BG_HEIGHT as usize {
                    add_pixel(pixels, x, y + 1, star.color, intensity * 0.28);
                }
            }
        }
    }
}

const BAYER_4X4: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

fn quantize(value: f32, threshold: u8) -> u8 {
    let value = value.clamp(0.0, 255.0) as u16;
    let level = value / 8;
    let remainder = value % 8;
    let rounded = level + u16::from(remainder * 2 > threshold as u16);
    (rounded.min(31) * 8) as u8
}

fn add_color(destination: &mut [f32; 3], color: [f32; 3], alpha: f32) {
    destination[0] += color[0] * alpha;
    destination[1] += color[1] * alpha;
    destination[2] += color[2] * alpha;
}

fn add_pixel(pixels: &mut [Rgb8Pixel], x: usize, y: usize, color: [f32; 3], intensity: f32) {
    let pixel = &mut pixels[y * BG_WIDTH as usize + x];
    pixel.r = (pixel.r as f32 + color[0] * intensity).min(255.0) as u8;
    pixel.g = (pixel.g as f32 + color[1] * intensity).min(255.0) as u8;
    pixel.b = (pixel.b as f32 + color[2] * intensity).min(255.0) as u8;
}

fn next_random(seed: &mut u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_zero_point_frame() {
        let mut background = CosmicBg::new();
        background.render(true);
        let pixels = background.pixels.as_slice();
        let center = pixels[(BG_HEIGHT as usize / 2) * BG_WIDTH as usize + BG_WIDTH as usize / 2];
        let corner = pixels[0];
        let center_luma = u16::from(center.r) * 3 + u16::from(center.g) * 6 + u16::from(center.b);
        let corner_luma = u16::from(corner.r) * 3 + u16::from(corner.g) * 6 + u16::from(corner.b);

        assert!(
            center_luma > corner_luma * 3,
            "center={center_luma}, corner={corner_luma}"
        );
    }
}
