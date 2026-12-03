//! Renderer policy, deliberately independent of the app's Experience registry.
//! The plain renderer defaults to Classic; the app publishes resolved typed features each frame.

use bevy::prelude::*;
use bevy::render::extract_resource::ExtractResource;

#[derive(Resource, Clone, Copy, Debug, Default, PartialEq, Eq, ExtractResource)]
pub struct ModernLighting {
    pub shadows: bool,
    pub fog: bool,
    pub bloom: bool,
    pub tone_mapping: bool,
    pub colour_grading: bool,
    /// Linear HDR frame: every world shader decodes its gamma result to linear light at its exit
    /// (row 20.y), the Plus combine skips its decode (`LINEAR_IN`), and the camera's own Bevy
    /// tonemapper may run. Off, the frame holds gamma bytes as before.
    pub linear_hdr: bool,
}

/// Classic valley haze: height fog on top of the WoW linear fog. `strength` 0 is off (byte-identical rows), up to 0.5;
/// density is `strength * 0.04` per yd at `base_y` and falls by e per `1 / falloff` yd above it.
#[derive(Resource, Clone, Copy, Debug, Default, PartialEq, ExtractResource)]
pub struct ClassicHaze {
    pub strength: f32,
    pub base_y: f32,
    pub falloff: f32,
}

impl ModernLighting {
    pub fn post_process(self) -> bool {
        self.bloom || self.tone_mapping || self.colour_grading || self.linear_hdr
    }
}

/// Occupies only previously zero spare lanes. Classic is a byte-identical no-op.
/// Also packs the shadow opt-in into row 12.w; all disabled lanes stay untouched.
/// Height is relative to the eye, avoiding a sea-level assumption on elevated continents.
pub(crate) fn pack_haze(rows: &mut [[f32; 4]; 21], policy: ModernLighting, haze: ClassicHaze) {
    if !policy.fog && haze.strength > 0.0 {
        rows[5][2] = haze.strength.min(0.5);
        rows[19][2] = haze.base_y;
        rows[19][3] = haze.falloff;
    }
}

pub(crate) fn pack_fog(rows: &mut [[f32; 4]; 21], policy: ModernLighting, eye_y: f32) {
    if policy.shadows {
        rows[12][3] = 1.0;
    }
    if policy.fog {
        rows[5][2] = 1.0;
        rows[19][2] = eye_y - 8.0;
        rows[19][3] = 0.025;
    }
    if policy.linear_hdr {
        rows[20][1] = 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_does_not_touch_a_single_light_byte() {
        let mut rows = [[3.0; 4]; 21];
        let before = rows;
        pack_fog(&mut rows, ModernLighting::default(), 100.0);
        assert_eq!(rows, before);
        assert!(!ModernLighting::default().post_process());
    }

    #[test]
    fn shadows_touch_only_row_12_w_and_do_not_enable_postprocess() {
        let mut rows = [[3.0; 4]; 21];
        let mut expected = rows;
        expected[12][3] = 1.0;
        let policy = ModernLighting {
            shadows: true,
            ..default()
        };
        pack_fog(&mut rows, policy, 100.0);
        assert_eq!(rows, expected);
        assert!(!policy.post_process());
        // The world pack starts from zero each frame, so disabling clears the lane.
        let mut fresh = [[0.0; 4]; 21];
        pack_fog(&mut fresh, ModernLighting::default(), 100.0);
        assert_eq!(fresh[12][3], 0.0);
    }

    #[test]
    fn fog_uses_only_spare_lanes_and_not_postprocess_switches() {
        let mut rows = [[0.0; 4]; 21];
        pack_fog(
            &mut rows,
            ModernLighting {
                fog: true,
                ..default()
            },
            100.0,
        );
        assert_eq!(rows[5], [0.0, 0.0, 1.0, 0.0]);
        assert_eq!(rows[19], [0.0, 0.0, 92.0, 0.025]);
        rows[5][2] = 0.0;
        rows[19][2] = 0.0;
        rows[19][3] = 0.0;
        assert_eq!(rows, [[0.0; 4]; 21]);
    }

    #[test]
    fn linear_hdr_uses_only_row_20_y_and_switches_the_plus_combine() {
        let mut rows = [[0.0; 4]; 21];
        let policy = ModernLighting {
            linear_hdr: true,
            ..default()
        };
        pack_fog(&mut rows, policy, 100.0);
        assert_eq!(rows[20], [0.0, 1.0, 0.0, 0.0]);
        rows[20][1] = 0.0;
        assert_eq!(rows, [[0.0; 4]; 21]);
        assert!(policy.post_process());
    }
}
