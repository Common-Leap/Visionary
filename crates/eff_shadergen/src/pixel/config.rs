//! The compiled settings of a part's pixel half (generator.md 2b/2c), read from its emitter data.

/// Per texture slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Tex {
    /// The sampler slot is used (SamplerK.TextureID set).
    pub present: bool,
    /// TexColorKInputType (0x900 + k): 0 rgb, 1 one, 2 1 - rgb, 3 alpha, 4 1 - alpha.
    pub color_input: u8,
    /// TexAlphaKInputType (0x903 + k): 0 a, 1 r, 2 one, 3 1 - a, 4 1 - r.
    pub alpha_input: u8,
    /// SamplerK.MipLevelLimit (0xa04 + 0x20 k): the fetch clamps the hardware's level to 2
    /// (every corpus value is 1, and every clamp is to 2 whatever MaxLOD holds).
    pub mip_limit: bool,
    /// TextureAnimK.PatternAnimType = 5: an array texture, the layer from the pattern.
    pub array: bool,
    /// SamplerK.IsSquareRgb (0xa07 + 0x20 k): the fetched rgb is squared.
    pub square_rgb: bool,
    /// TextureAnimK.IsCrossfade (0xa59 + 0x10 k): an array texture blends into its next layer.
    pub crossfade: bool,
}

/// The compiled settings a pixel half is specialised on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Config {
    /// ColorCombinerProcess (0x8f8) and AlphaCombinerProcess (0x8f9).
    pub color_combiner: u8,
    pub alpha_combiner: u8,
    /// Texture1/2ColorBlend (0x8fa/0x8fb), Texture1/2AlphaBlend (0x8fd/0x8fe): 0 multiply,
    /// 1 add, 2 subtract.
    pub color_blend: [u8; 2],
    pub alpha_blend: [u8; 2],
    /// PrimitiveColorBlend / PrimitiveAlphaBlend (0x8fc / 0x8ff).
    pub prim_color_blend: u8,
    pub prim_alpha_blend: u8,
    /// PrimitiveColorInputType / PrimitiveAlphaInputType (0x906 / 0x907).
    pub prim_color_input: u8,
    pub prim_alpha_input: u8,
    pub tex: [Tex; 3],
    /// ShaderType (0x908): 0 normal, 1 refraction, 2 distortion.
    pub shader_type: u8,
    /// ApplyAlpha (0x909) and IsDistortionByCameraDistance (0x90a).
    pub apply_alpha: u8,
    pub by_camera: u8,
    /// IsSoftParticle (0x994), IsFresnelAlpha (0x995), IsDecal (0x998).
    pub soft: u8,
    pub fresnel: u8,
    pub decal: bool,
    /// IsAlphaTest (0x89c).
    pub alpha_test: bool,
    /// CustomShaderIndex (0x924), CustomShaderFlag (0x928).
    pub custom: u32,
    pub custom_flag: u32,
    /// CustomShaderSwitch (0x930).
    pub custom_switch: u32,
    /// The particle is a mesh (a primitive, or IsTriming): it has a vertex colour varying.
    pub mesh: bool,
    /// Stripe plugin parts (EP01-04).
    pub stripe: bool,
}

fn u8_at(d: &[u8], o: usize) -> u8 {
    d.get(o).copied().unwrap_or(0)
}
fn u32_at(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .unwrap_or(0)
}

impl Config {
    /// The settings of a part: its emitter data (effect_library `binary_data`, v22 layout) and
    /// sub-section magics.
    pub fn from_part(data: &[u8], subsections: &[String]) -> Config {
        let d = data;
        let mut tex = [Tex::default(); 3];
        for (k, t) in tex.iter_mut().enumerate() {
            let s = 0x9f0 + 0x20 * k;
            t.present = !d
                .get(s..s + 8)
                .is_some_and(|b| b.iter().all(|x| *x == 0xff));
            t.color_input = u8_at(d, 0x900 + k);
            t.alpha_input = u8_at(d, 0x903 + k);
            t.mip_limit = u8_at(d, s + 0x14) != 0;
            t.array = u8_at(d, 0xa50 + 0x10 * k) == 5;
            t.square_rgb = u8_at(d, s + 0x17) != 0;
            t.crossfade = t.array && u8_at(d, 0xa59 + 0x10 * k) != 0;
        }
        Config {
            color_combiner: u8_at(d, 0x8f8),
            alpha_combiner: u8_at(d, 0x8f9),
            color_blend: [u8_at(d, 0x8fa), u8_at(d, 0x8fb)],
            alpha_blend: [u8_at(d, 0x8fd), u8_at(d, 0x8fe)],
            prim_color_blend: u8_at(d, 0x8fc),
            prim_alpha_blend: u8_at(d, 0x8ff),
            prim_color_input: u8_at(d, 0x906),
            prim_alpha_input: u8_at(d, 0x907),
            tex,
            shader_type: u8_at(d, 0x908),
            apply_alpha: u8_at(d, 0x909),
            by_camera: u8_at(d, 0x90a),
            soft: u8_at(d, 0x994),
            fresnel: u8_at(d, 0x995),
            decal: u8_at(d, 0x998) != 0,
            alpha_test: u8_at(d, 0x89c) != 0,
            custom: u32_at(d, 0x924),
            custom_flag: u32_at(d, 0x928),
            custom_switch: u32_at(d, 0x930),
            mesh: u32_at(d, 0x8c4) != 0 || u8_at(d, 0x8a9) != 0,
            stripe: subsections.iter().any(|s| s.starts_with("EP")),
        }
    }

    /// Named switch values, for reports.
    pub fn features(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("color combiner".into(), self.color_combiner.to_string()),
            ("alpha combiner".into(), self.alpha_combiner.to_string()),
            (
                "tex1/2 color blend".into(),
                format!("{}{}", self.color_blend[0], self.color_blend[1]),
            ),
            (
                "tex1/2 alpha blend".into(),
                format!("{}{}", self.alpha_blend[0], self.alpha_blend[1]),
            ),
            (
                "prim color/alpha input".into(),
                format!("{}{}", self.prim_color_input, self.prim_alpha_input),
            ),
            (
                "prim color/alpha blend".into(),
                format!("{}{}", self.prim_color_blend, self.prim_alpha_blend),
            ),
            ("shader type".into(), self.shader_type.to_string()),
            (
                "apply alpha/by camera".into(),
                format!("{}{}", self.apply_alpha, self.by_camera),
            ),
            ("soft".into(), self.soft.to_string()),
            ("fresnel".into(), self.fresnel.to_string()),
            ("decal".into(), self.decal.to_string()),
            ("alpha test".into(), self.alpha_test.to_string()),
            ("custom".into(), self.custom.to_string()),
            ("custom flag".into(), self.custom_flag.to_string()),
            ("custom switch".into(), self.custom_switch.to_string()),
            ("mesh".into(), self.mesh.to_string()),
            ("stripe".into(), self.stripe.to_string()),
        ];
        for (k, t) in self.tex.iter().enumerate() {
            v.push((
                format!("tex{k} in color/alpha, mip, array, square"),
                if t.present {
                    format!(
                        "{}{} {} {}{} {}",
                        t.color_input,
                        t.alpha_input,
                        u8::from(t.mip_limit),
                        u8::from(t.array),
                        if t.crossfade { "x" } else { "" },
                        u8::from(t.square_rgb)
                    )
                } else {
                    "absent".into()
                },
            ));
        }
        v
    }
}
