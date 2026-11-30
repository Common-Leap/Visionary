//! The stripe settings a stripe vertex half is compiled for, read from the part's EP section.

/// The emitter plugin a part draws through (runtime.md 1: the EP section that carries its data).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Plugin {
    /// EP01: the stripe joins the particles (lightning, lines). The vertex v coordinate is
    /// Attr1.w, the history index Attr2.w.
    Connection,
    /// EP02: the history stripe; its halves are EP01's.
    Stripe,
    /// EP03: the trail. The history index is Attr1.w, the texture v coordinates Attr3.xyz.
    Super,
    /// EP04: the area loop (a particle program with the plugin block, no plugin attributes).
    AreaLoop,
}

/// The stripe settings that change a stripe vertex half.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StripeConfig {
    pub plugin: Plugin,
    /// How the stripe's width is turned (word 0). EP03: 0 toward the eye, about the history
    /// direction Attr2; 1 across Attr4 and the stripe direction; 2 along Attr4 as given; 3 the
    /// camera-forward / history-direction blend. EP01 / EP02: 0 across the camera axis and the
    /// stripe direction; 2 along Attr2 as given; 1 across Attr2 and the stripe direction (by
    /// analogy with EP03 1, no corpus half has it); 3 as 0. Every shape but EP01 / EP02 0 and 3
    /// turns the side once more across the stripe direction on the second pass.
    pub shape: u8,
    /// EP03 word 1: the history is in emitter space, placed by the emitter matrix.
    pub local: bool,
    /// EP01 / EP02 word 4 = 5: a random flip of a texture with a UV transform is one minus the
    /// coordinate, not its negation (the three palutena halves; robot's, with word 4 = 5 and no
    /// transform, and every other connection stripe negate).
    pub flip_from_one: bool,
}

impl StripeConfig {
    /// The stripe settings of a part's sub-sections (magic, data), or `None` without an EP
    /// section.
    pub fn from_sections<M: AsRef<[u8]>, D: AsRef<[u8]>>(sections: &[(M, D)]) -> Option<Self> {
        let (m, d) = sections
            .iter()
            .find(|(m, _)| m.as_ref().starts_with(b"EP"))?;
        let plugin = match m.as_ref() {
            b"EP01" => Plugin::Connection,
            b"EP02" => Plugin::Stripe,
            b"EP03" => Plugin::Super,
            b"EP04" => Plugin::AreaLoop,
            _ => return None,
        };
        let d = d.as_ref();
        let word = |k: usize| {
            d.get(4 * k..4 * k + 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                .unwrap_or(0)
        };
        let (shape, local) = match plugin {
            Plugin::Super => (word(0).min(3) as u8, word(1) != 0),
            Plugin::Connection | Plugin::Stripe => (word(0).min(3) as u8, false),
            Plugin::AreaLoop => (0, false),
        };
        let flip_from_one = matches!(plugin, Plugin::Connection | Plugin::Stripe) && word(4) == 5;
        Some(Self {
            plugin,
            shape,
            local,
            flip_from_one,
        })
    }

    /// Whether the half reads the plugin attributes (EP01-EP03), not the particle streams.
    pub fn is_stripe(&self) -> bool {
        self.plugin != Plugin::AreaLoop
    }
}
