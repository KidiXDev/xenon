#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }
}

/// Client area in texture pixels, even-sized for NV12.
pub fn client_crop(
    frame_bounds: Rect,
    client: Rect,
    frame_width: u32,
    frame_height: u32,
) -> Option<Rect> {
    if frame_bounds.is_empty() || client.is_empty() || frame_width < 2 || frame_height < 2 {
        return None;
    }
    let scale_x = f64::from(frame_width) / f64::from(frame_bounds.width());
    let scale_y = f64::from(frame_height) / f64::from(frame_bounds.height());
    let to_x = |screen: i32| ((f64::from(screen - frame_bounds.left)) * scale_x).round() as i32;
    let to_y = |screen: i32| ((f64::from(screen - frame_bounds.top)) * scale_y).round() as i32;
    let left = to_x(client.left).clamp(0, frame_width as i32);
    let top = to_y(client.top).clamp(0, frame_height as i32);
    let right = to_x(client.right).clamp(0, frame_width as i32);
    let bottom = to_y(client.bottom).clamp(0, frame_height as i32);
    let width = (right - left) & !1;
    let height = (bottom - top) & !1;
    (width >= 2 && height >= 2).then(|| Rect::new(left, top, left + width, top + height))
}

/// Largest even size that fits `max` (0 = unbounded), keeps the aspect ratio
/// and never exceeds the source.
pub fn fit_size(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let limit = |max: u32, size: u32| {
        if max == 0 {
            1.0
        } else {
            f64::from(max) / f64::from(size.max(1))
        }
    };
    let scale = limit(max_width, width)
        .min(limit(max_height, height))
        .min(1.0);
    let even = |size: u32| ((f64::from(size) * scale).floor() as u32 & !1).max(2);
    (even(width), even(height))
}

pub fn to_client(width: i32, height: i32, x: f32, y: f32) -> (i32, i32) {
    let x = x.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    let max_x = (width - 1).max(0);
    let max_y = (height - 1).max(0);
    (
        (x * max_x as f32).round() as i32,
        (y * max_y as f32).round() as i32,
    )
}

pub fn to_screen(client: Rect, x: f32, y: f32) -> (i32, i32) {
    let (cx, cy) = to_client(client.width(), client.height(), x, y);
    (client.left + cx, client.top + cy)
}

pub fn magpie_points(src: Rect, dest: Rect, x: f32, y: f32) -> ((i32, i32), (i32, i32)) {
    let (sx, sy) = to_screen(src, x, y);
    let inside = |value: i32, low: i32, high: i32| {
        if high - low > 2 {
            value.clamp(low + 1, high - 2)
        } else {
            value
        }
    };
    (
        (
            inside(sx, src.left, src.right),
            inside(sy, src.top, src.bottom),
        ),
        to_screen(dest, x, y),
    )
}

pub fn to_absolute(virtual_desktop: Rect, x: i32, y: i32) -> (i32, i32) {
    let scale = |value: i32, origin: i32, size: i32| -> i32 {
        if size <= 1 {
            return 0;
        }
        let offset = i64::from((value - origin).clamp(0, size - 1));
        ((offset * 65535 + i64::from(size - 1) / 2) / i64::from(size - 1)) as i32
    };
    (
        scale(x, virtual_desktop.left, virtual_desktop.width()),
        scale(y, virtual_desktop.top, virtual_desktop.height()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_within_the_requested_box() {
        assert_eq!(fit_size(2560, 1440, 1280, 720), (1280, 720));
        assert_eq!(
            fit_size(1440, 1080, 1280, 720),
            (960, 720),
            "4:3 keeps its shape"
        );
        assert_eq!(
            fit_size(1280, 720, 1920, 1080),
            (1280, 720),
            "never upscales"
        );
        assert_eq!(
            fit_size(1920, 1080, 0, 0),
            (1920, 1080),
            "zero means native"
        );
        assert_eq!(fit_size(1921, 1081, 0, 0), (1920, 1080), "even for NV12");
        assert_eq!(fit_size(1366, 768, 1280, 720), (1280, 718));
        assert_eq!(fit_size(1920, 1080, 960, 0), (960, 540), "one bound");
        assert_eq!(fit_size(1920, 1080, 1, 1), (2, 2));
    }

    #[test]
    fn crops_title_bar_and_borders() {
        // Window at (100,100) 816x639 with a 31px title bar and 8px borders.
        let bounds = Rect::new(100, 100, 916, 739);
        let client = Rect::new(108, 131, 908, 731);
        let crop = client_crop(bounds, client, 816, 639).unwrap();
        assert_eq!(crop, Rect::new(8, 31, 808, 631));
    }

    #[test]
    fn scales_when_texture_is_larger_than_bounds() {
        let bounds = Rect::new(0, 0, 400, 300);
        let client = Rect::new(0, 30, 400, 300);
        let crop = client_crop(bounds, client, 800, 600).unwrap();
        assert_eq!(crop, Rect::new(0, 60, 800, 600));
    }

    #[test]
    fn crop_is_even_and_clamped() {
        let bounds = Rect::new(0, 0, 101, 101);
        let client = Rect::new(-5, -5, 200, 200);
        let crop = client_crop(bounds, client, 101, 101).unwrap();
        assert_eq!(crop, Rect::new(0, 0, 100, 100));
        assert!(client_crop(bounds, Rect::new(0, 0, 0, 0), 101, 101).is_none());
    }

    #[test]
    fn maps_touch_to_screen() {
        let client = Rect::new(100, 200, 1380, 920);
        assert_eq!(to_screen(client, 0.0, 0.0), (100, 200));
        assert_eq!(to_screen(client, 1.0, 1.0), (1379, 919));
        assert_eq!(to_screen(client, 0.5, 0.5), (740, 560));
        assert_eq!(to_screen(client, -3.0, 9.0), (100, 919));
    }

    #[test]
    fn maps_touch_through_magpie() {
        let src = Rect::new(108, 131, 908, 731);
        let fullscreen = Rect::new(240, 0, 1680, 1080);
        assert_eq!(
            magpie_points(src, fullscreen, 0.5, 0.5),
            ((508, 431), (960, 540))
        );
        assert_eq!(
            magpie_points(src, fullscreen, 0.0, 1.0),
            ((109, 729), (240, 1079)),
            "game point stays inside the scaled area"
        );

        let windowed = Rect::new(-25, 16, 1042, 816);
        let (game, picture) = magpie_points(src, windowed, 0.25, 0.75);
        assert_eq!(game, (308, 580));
        assert_eq!(picture, (242, 615));
        assert!(src.contains(game));
        assert!(windowed.contains(picture));

        let letterboxed = Rect::new(0, 60, 1920, 1020);
        let (_, picture) = magpie_points(src, letterboxed, 1.0, 0.0);
        assert_eq!(picture, (1919, 60), "picture point skips the black bars");
        assert!(!Rect::new(0, 0, 10, 10).contains((10, 5)));
    }

    #[test]
    fn maps_screen_to_absolute() {
        let desktop = Rect::new(-1920, 0, 1920, 1080);
        assert_eq!(to_absolute(desktop, -1920, 0), (0, 0));
        assert_eq!(to_absolute(desktop, 1919, 1079), (65535, 65535));
        let (x, _) = to_absolute(desktop, 0, 0);
        assert!((32760..=32780).contains(&x));
    }
}
