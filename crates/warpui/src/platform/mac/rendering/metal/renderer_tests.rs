use pathfinder_geometry::rect::RectF;
use pathfinder_geometry::vector::vec2f;

use super::{PixelRoi, RoiUvMapping, roi_bucket_size};

#[test]
fn test_odd_dimension_roi_uv_mapping_covers_full_extent() {
    // 3x3 odd-dimension drawable: half-res uses ceil division -> 2x2 active blur texels inside a
    // 32x32 bucketed half-res texture and 64x64 backdrop texture.
    let roi = PixelRoi::from_bounds_padded(RectF::new(vec2f(0.0, 0.0), vec2f(3.0, 3.0)), 8, 3, 3)
        .expect("non-empty ROI");
    assert_eq!(
        roi,
        PixelRoi {
            x0: 0,
            y0: 0,
            x1: 3,
            y1: 3
        }
    );

    let mapping = RoiUvMapping::new(roi, 64, 64, 32, 32);
    assert_eq!(mapping.roi_origin, vec2f(0.0, 0.0));
    assert!(mapping.backdrop_uv_min.x() < mapping.backdrop_uv_max.x());
    assert!(mapping.blur_uv_min.x() < mapping.blur_uv_max.x());

    // Leftmost (0.5), middle (1.5), and rightmost (2.5) pixel centers map cleanly across both
    // half-res texels (0.5/32 .. 1.5/32) instead of collapsing onto a single column.
    let blur_mid = 1.5 * mapping.blur_uv_scale.x();
    assert!((blur_mid - (1.0 / 32.0)).abs() < 1e-6);
    let blur_right =
        (2.5 * mapping.blur_uv_scale.x()).clamp(mapping.blur_uv_min.x(), mapping.blur_uv_max.x());
    assert!((blur_right - (1.5 / 32.0)).abs() < 1e-6);
}

#[test]
fn test_single_pixel_roi_uv_bounds_are_valid() {
    let roi = PixelRoi::from_bounds_padded(RectF::new(vec2f(0.0, 0.0), vec2f(1.0, 1.0)), 0, 1, 1)
        .expect("1x1 ROI");
    let mapping = RoiUvMapping::new(roi, 1, 1, 1, 1);
    assert!(mapping.backdrop_uv_min.x() <= mapping.backdrop_uv_max.x());
    assert!(mapping.blur_uv_min.x() <= mapping.blur_uv_max.x());
}

#[test]
fn test_roi_union_contains_and_bucketing() {
    let a = PixelRoi {
        x0: 100,
        y0: 200,
        x1: 400,
        y1: 300,
    };
    let b = PixelRoi {
        x0: 100,
        y0: 310,
        x1: 400,
        y1: 420,
    };
    let merged = a.union(b);
    assert!(merged.contains(a));
    assert!(merged.contains(b));
    assert_eq!(merged.width(), 300);
    assert_eq!(merged.height(), 220);

    assert_eq!(roi_bucket_size(300, 3840), 320);
    assert_eq!(roi_bucket_size(3, 3), 3);
}
