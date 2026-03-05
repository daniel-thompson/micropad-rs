use core::f32::consts::PI;

pub trait MathExt {
    /// Sine approximation
    ///
    /// Whether the 'q' stands for 'quick' or 'quadratic' is deliberately left
    /// ambiguous!
    fn qsin(self) -> f32;
}

impl MathExt for f32 {
    fn qsin(self) -> f32 {
        const TWO_PI: f32 = PI * 2.0;
        const B: f32 = 4.0 / PI;
        const C: f32 = -4.0 / (PI * PI);
        const P: f32 = 0.225; // smoothing constant

        let mut x = self;
        x %= TWO_PI;
        if x > PI {
            x -= TWO_PI;
        } else if x < -PI {
            x += TWO_PI;
        }

        let y = B * x + C * x * x.abs();
        P * (y * y.abs() - y) + y
    }
}
