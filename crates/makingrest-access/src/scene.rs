//! Project a 3D position to screen pixels. Pure arithmetic on plain values.
//!
//! Matrices are row-major and multiply column vectors: `clip = M * [x, y, z, 1]`,
//! so a translation sits in elements 3, 7 and 11, and elements 12 to 15 give clip `w`.
//! Transpose a matrix that is stored for row vectors before passing it in.
//!
//! Normalized device coordinates run from -1 to 1 with `y` up. Screen coordinates
//! start at the top left with `y` down. Clip `z` is not computed, so there is no
//! near or far plane test beyond `w > 0`.

use serde::{Deserialize, Serialize};

/// A position in the space the matrix maps from.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vector3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// A row-major 4x4 matrix: element `row * 4 + column`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix4(pub [f64; 16]);

/// A position in pixels from the top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenPoint {
    pub x: f32,
    pub y: f32,
}

/// Where a position is for the camera, or that it could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionStatus {
    OnScreen,
    /// In front of the camera, but outside the screen.
    OffScreen,
    /// Not in front of the camera (`w <= 0`).
    BehindCamera,
    /// The position, the matrix, or a value computed from them is not finite, or the screen has
    /// no size.
    InvalidPosition,
    ReadFailed,
}

/// Project `position` onto a `width` by `height` screen.
///
/// Returns `None` when a dimension is zero, any input or intermediate value is not
/// finite, the position is not in front of the camera (`w <= 0`), or it falls outside
/// the screen. The screen edges themselves are inside.
pub fn project(
    matrix: &Matrix4,
    position: Vector3,
    width: u32,
    height: u32,
) -> Option<ScreenPoint> {
    project_with_status(matrix, position, width, height).ok()
}

/// Like [`project`], with the reason when there is no point. The reason is never `OnScreen` or
/// `ReadFailed`.
pub fn project_with_status(
    matrix: &Matrix4,
    position: Vector3,
    width: u32,
    height: u32,
) -> Result<ScreenPoint, ProjectionStatus> {
    if width == 0 || height == 0 {
        return Err(ProjectionStatus::InvalidPosition);
    }
    let m = &matrix.0;
    let Vector3 { x, y, z } = position;
    if !m.iter().chain(&[x, y, z]).all(|value| value.is_finite()) {
        return Err(ProjectionStatus::InvalidPosition);
    }

    let row = |i: usize| finite(m[i] * x + m[i + 1] * y + m[i + 2] * z + m[i + 3]);
    let clip_x = row(0)?;
    let clip_y = row(4)?;
    let clip_w = row(12)?;
    if clip_w <= 0.0 {
        return Err(ProjectionStatus::BehindCamera);
    }

    let ndc_x = finite(clip_x / clip_w)?;
    let ndc_y = finite(clip_y / clip_w)?;
    if ndc_x.abs() > 1.0 || ndc_y.abs() > 1.0 {
        return Err(ProjectionStatus::OffScreen);
    }

    Ok(ScreenPoint {
        x: ((ndc_x + 1.0) * f64::from(width) / 2.0) as f32,
        y: ((1.0 - ndc_y) * f64::from(height) / 2.0) as f32,
    })
}

fn finite(value: f64) -> Result<f64, ProjectionStatus> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(ProjectionStatus::InvalidPosition)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY: Matrix4 = Matrix4([
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]);

    /// Clip `w` is the position's `z`.
    const PERSPECTIVE: Matrix4 = Matrix4([
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 1.0, 0.0,
    ]);

    fn with(mut matrix: Matrix4, changes: &[(usize, f64)]) -> Matrix4 {
        for &(index, value) in changes {
            matrix.0[index] = value;
        }
        matrix
    }

    fn at(matrix: &Matrix4, x: f64, y: f64, z: f64) -> Option<(f32, f32)> {
        project(matrix, Vector3 { x, y, z }, 800, 600).map(|point| (point.x, point.y))
    }

    #[test]
    fn identity_maps_the_origin_to_the_center_with_y_up() {
        assert_eq!(at(&IDENTITY, 0.0, 0.0, 0.0), Some((400.0, 300.0)));
        assert_eq!(at(&IDENTITY, 0.5, 0.5, 0.0), Some((600.0, 150.0)));
    }

    #[test]
    fn translation_is_read_from_the_last_column() {
        let matrix = with(IDENTITY, &[(3, 0.5), (7, -0.5)]);
        assert_eq!(at(&matrix, 0.0, 0.0, 0.0), Some((600.0, 450.0)));
    }

    #[test]
    fn rows_multiply_the_position() {
        // x takes y and y takes z, which a transposed matrix would not do.
        let matrix = with(IDENTITY, &[(0, 0.0), (1, 1.0), (5, 0.0), (6, 1.0)]);
        assert_eq!(at(&matrix, 0.0, 0.5, -0.5), Some((600.0, 450.0)));
    }

    #[test]
    fn scale_applies_to_each_axis() {
        let matrix = with(IDENTITY, &[(0, 0.5), (5, 0.25)]);
        assert_eq!(at(&matrix, 1.0, 1.0, 0.0), Some((600.0, 225.0)));
    }

    #[test]
    fn perspective_divides_by_w() {
        assert_eq!(at(&PERSPECTIVE, 1.0, 1.0, 2.0), Some((600.0, 150.0)));
        assert_eq!(at(&PERSPECTIVE, 1.0, 1.0, 4.0), Some((500.0, 225.0)));
    }

    #[test]
    fn positions_behind_or_on_the_camera_plane_are_rejected() {
        assert_eq!(at(&PERSPECTIVE, 0.0, 0.0, -1.0), None);
        assert_eq!(at(&PERSPECTIVE, 0.0, 0.0, 0.0), None);
        assert_eq!(at(&PERSPECTIVE, 0.0, 0.0, -0.0), None);
    }

    #[test]
    fn positions_outside_the_screen_are_rejected() {
        let past = 1.0 + f64::EPSILON;
        for (x, y) in [(past, 0.0), (-past, 0.0), (0.0, past), (0.0, -past)] {
            assert_eq!(at(&IDENTITY, x, y, 0.0), None, "{x}, {y}");
        }
    }

    #[test]
    fn screen_edges_are_inside() {
        assert_eq!(at(&IDENTITY, -1.0, 1.0, 0.0), Some((0.0, 0.0)));
        assert_eq!(at(&IDENTITY, 1.0, 1.0, 0.0), Some((800.0, 0.0)));
        assert_eq!(at(&IDENTITY, -1.0, -1.0, 0.0), Some((0.0, 600.0)));
        assert_eq!(at(&IDENTITY, 1.0, -1.0, 0.0), Some((800.0, 600.0)));
    }

    #[test]
    fn zero_dimensions_are_rejected() {
        let origin = Vector3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        };
        for (width, height) in [(0, 600), (800, 0), (0, 0)] {
            assert_eq!(project(&IDENTITY, origin, width, height), None);
        }
        assert_eq!(
            project(&IDENTITY, origin, 1, 1),
            Some(ScreenPoint { x: 0.5, y: 0.5 })
        );
    }

    #[test]
    fn inputs_that_are_not_finite_are_rejected() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(at(&IDENTITY, bad, 0.0, 0.0), None);
            assert_eq!(at(&IDENTITY, 0.0, bad, 0.0), None);
            assert_eq!(at(&IDENTITY, 0.0, 0.0, bad), None);
            for index in 0..16 {
                let matrix = with(IDENTITY, &[(index, bad)]);
                assert_eq!(at(&matrix, 0.0, 0.0, 0.0), None, "element {index}");
            }
        }
    }

    #[test]
    fn intermediates_that_overflow_are_rejected() {
        // w overflows to infinity, which would otherwise divide down to the center.
        let matrix = with(IDENTITY, &[(12, f64::MAX)]);
        assert_eq!(at(&matrix, 2.0, 0.0, 0.0), None);
        // x / w overflows.
        let matrix = with(IDENTITY, &[(15, f64::MIN_POSITIVE)]);
        assert_eq!(at(&matrix, 1e10, 0.0, 0.0), None);
    }

    #[test]
    fn a_position_without_a_point_has_a_reason() {
        use ProjectionStatus::{BehindCamera, InvalidPosition, OffScreen};
        let overflow = with(IDENTITY, &[(12, f64::MAX)]);
        let bad = with(IDENTITY, &[(0, f64::NAN)]);
        for (matrix, x, z, width, wanted) in [
            (&PERSPECTIVE, 3.0, 2.0, 800, OffScreen),
            (&PERSPECTIVE, 0.0, 0.0, 800, BehindCamera),
            (&PERSPECTIVE, 3.0, -2.0, 800, BehindCamera),
            (&PERSPECTIVE, f64::NAN, 2.0, 800, InvalidPosition),
            (&PERSPECTIVE, 0.0, 2.0, 0, InvalidPosition),
            (&overflow, 2.0, 0.0, 800, InvalidPosition),
            (&bad, 0.0, 0.0, 800, InvalidPosition),
        ] {
            let position = Vector3 { x, y: 0.0, z };
            let found = project_with_status(matrix, position, width, 600);
            assert_eq!(found, Err(wanted), "{x}, {z}");
        }
    }

    #[test]
    fn large_coordinates_keep_f64_precision() {
        // In f32 the quarter unit offsets vanish and both axes land on the center.
        let matrix = with(IDENTITY, &[(3, -1e9), (7, -1e9)]);
        assert_eq!(
            at(&matrix, 1e9 + 0.25, 1e9 - 0.25, 0.0),
            Some((500.0, 375.0))
        );
    }
}
