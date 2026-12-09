//! Messung: Wie genau trifft das Nachzeichnen echte Ecken?
//! Testbild mit bekannten Formen (kantengeglättet gerastert), danach für jede echte
//! Ecke der Abstand zum nächsten Knoten des Ergebnisses (in Bildpixeln).
//!   cargo run --release --example ecken [-- bild.png]
use nz_core::vector::{self, Cmd, Doc, Opts, Pt, Shape};

fn poly_star(cx: f64, cy: f64, r1: f64, r2: f64, n: usize, rot: f64) -> Vec<Pt> {
    (0..2 * n)
        .map(|i| {
            let a = rot + i as f64 * std::f64::consts::PI / n as f64;
            let r = if i % 2 == 0 { r1 } else { r2 };
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect()
}

fn poly_reg(cx: f64, cy: f64, r: f64, n: usize, rot: f64) -> Vec<Pt> {
    (0..n)
        .map(|i| {
            let a = rot + i as f64 * 2.0 * std::f64::consts::PI / n as f64;
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect()
}

fn inside(p: Pt, poly: &[Pt]) -> bool {
    let mut c = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) {
            c = !c;
        }
    }
    c
}

fn main() {
    let (w, h) = (480usize, 400usize);
    let polys: Vec<(&str, Vec<Pt>, [u8; 3])> = vec![
        ("Dreieck spitz", vec![[30.0, 130.0], [130.0, 110.0], [55.0, 25.0]], [200, 30, 30]),
        ("Quadrat gedreht", poly_reg(210.0, 75.0, 55.0, 4, 0.35), [20, 60, 180]),
        ("Achteck", poly_reg(350.0, 75.0, 55.0, 8, 0.2), [20, 140, 60]),
        ("Stern", poly_star(80.0, 220.0, 65.0, 26.0, 5, -1.5708), [230, 170, 20]),
        ("Keil 20°", vec![[170.0, 280.0], [300.0, 260.0], [172.0, 235.0]], [120, 40, 160]),
        ("Sechseck klein", poly_reg(390.0, 225.0, 16.0, 6, 0.1), [30, 30, 30]),
        ("Zehneck", poly_reg(440.0, 225.0, 30.0, 10, 0.0), [200, 90, 20]),
    ];
    // Rundungen: dürfen nicht spitz werden (nur für den Bildvergleich, keine Ecken)
    let mut round: Vec<Pt> = Vec::new();
    let (rx0, ry0, rx1, ry1, rr) = (30.0, 310.0, 150.0, 385.0, 18.0);
    for (cx, cy, a0) in [(rx1 - rr, ry0 + rr, -90.0f64), (rx1 - rr, ry1 - rr, 0.0), (rx0 + rr, ry1 - rr, 90.0), (rx0 + rr, ry0 + rr, 180.0)] {
        for k in 0..=24 {
            let a = (a0 + 90.0 * k as f64 / 24.0).to_radians();
            round.push([cx + rr * a.cos(), cy + rr * a.sin()]);
        }
    }
    let extra: Vec<(&str, Vec<Pt>, [u8; 3])> = vec![
        ("Rundrechteck", round, [40, 120, 200]),
        ("Kreis", poly_reg(230.0, 345.0, 38.0, 180, 0.0), [200, 40, 120]),
        ("Kreis klein", poly_reg(320.0, 345.0, 9.0, 90, 0.0), [20, 20, 20]),
        ("Tropfen", (0..120).map(|i| { let t = i as f64 / 120.0 * std::f64::consts::TAU; [410.0 + 45.0 * t.cos(), 345.0 + 22.0 * t.sin() * (1.0 + 0.6 * t.cos())] }).collect(), [90, 160, 40]),
    ];
    let ss = 8usize;
    let mut img = vec![255u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            for (_, p, c) in polys.iter().chain(extra.iter()) {
                let mut cov = 0usize;
                for sy in 0..ss {
                    for sx in 0..ss {
                        let q = [x as f64 + (sx as f64 + 0.5) / ss as f64, y as f64 + (sy as f64 + 0.5) / ss as f64];
                        if inside(q, p) {
                            cov += 1;
                        }
                    }
                }
                if cov > 0 {
                    let a = cov as f64 / (ss * ss) as f64;
                    let o = (y * w + x) * 4;
                    for k in 0..3 {
                        img[o + k] = (img[o + k] as f64 * (1.0 - a) + c[k] as f64 * a).round() as u8;
                    }
                }
            }
        }
    }
    if let Some(path) = std::env::args().nth(1) {
        std::fs::write(&path, vector::encode_png(w, h, &img)).unwrap();
    }
    let src = img.clone();
    let mut d = Doc::new(w, h, img);
    let o = Opts::default();
    d.run(0, &o, 0);
    let mut nodes: Vec<Pt> = Vec::new();
    for l in &d.layers {
        for sp in &l.subs {
            if let Shape::Path(c) = sp {
                for cmd in c {
                    match *cmd {
                        Cmd::M(x, y) | Cmd::L(x, y) | Cmd::C(_, _, _, _, x, y) | Cmd::Q(_, _, x, y) => nodes.push([x, y]),
                        Cmd::Z => {}
                    }
                }
            }
        }
    }
    let mut tot = 0.0;
    let mut cnt = 0usize;
    let mut worst = 0.0f64;
    for (name, p, _) in &polys {
        let mut ds = Vec::new();
        for c in p {
            let dmin = nodes.iter().map(|n| (n[0] - c[0]).hypot(n[1] - c[1])).fold(f64::MAX, f64::min);
            ds.push(dmin);
            tot += dmin;
            cnt += 1;
            worst = worst.max(dmin);
        }
        let mean = ds.iter().sum::<f64>() / ds.len() as f64;
        let mx = ds.iter().cloned().fold(0.0, f64::max);
        if std::env::var("DBG").is_ok() { for (c, dd) in p.iter().zip(&ds) { if *dd > 0.6 { let near: Vec<String> = nodes.iter().filter(|n| (n[0]-c[0]).hypot(n[1]-c[1]) < 9.0).map(|n| format!("({:.1},{:.1})", n[0], n[1])).collect(); println!("   Ecke ({:.1},{:.1}) {:.2}: {}", c[0], c[1], dd, near.join(" ")); } } }
        println!("{name:16} Ecken {:2}  mittel {:5.2} px  größte {:5.2} px", p.len(), mean, mx);
    }
    let big = d.render_rgba(&o, w * 4, h * 4, None);
    let mut ren = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            for k in 0..4 {
                let mut acc = 0u32;
                for sy in 0..4 {
                    for sx in 0..4 {
                        acc += big[((y * 4 + sy) * w * 4 + x * 4 + sx) * 4 + k] as u32;
                    }
                }
                ren[(y * w + x) * 4 + k] = (acc / 16) as u8;
            }
        }
    }
    let mut diff = 0u64;
    let mut bad = 0usize;
    for i in 0..w * h {
        let e: i32 = (0..3).map(|k| (ren[i * 4 + k] as i32 - src[i * 4 + k] as i32).abs()).max().unwrap();
        diff += e as u64;
        if e > 64 {
            bad += 1;
        }
    }
    if let Ok(dp) = std::env::var("DIFF") {
        let mut dm = vec![255u8; w * h * 4];
        for i in 0..w * h {
            let e: i32 = (0..3).map(|k| (ren[i * 4 + k] as i32 - src[i * 4 + k] as i32).abs()).max().unwrap();
            if e > 128 { dm[i * 4] = 255; dm[i * 4 + 1] = 0; dm[i * 4 + 2] = 0; } else if e > 40 { dm[i * 4] = 255; dm[i * 4 + 1] = 180; dm[i * 4 + 2] = 0; } else { for k in 0..3 { dm[i * 4 + k] = 200 + src[i * 4 + k] / 5; } }
        }
        std::fs::write(&dp, vector::encode_png(w, h, &dm)).unwrap();
        let mut by = std::collections::BTreeMap::new();
        for y in 0..h { for x in 0..w { let i = y * w + x; let e: i32 = (0..3).map(|k| (ren[i * 4 + k] as i32 - src[i * 4 + k] as i32).abs()).max().unwrap(); if e > 128 { *by.entry((x / 40, y / 40)).or_insert(0) += 1; } } }
        println!("{by:?}");
    }
    let mut rd = 0u64;
    for y in 300..h { for x in 0..w { let i = y * w + x; rd += (0..3).map(|k| (ren[i * 4 + k] as i32 - src[i * 4 + k] as i32).abs()).max().unwrap() as u64; } }
    println!("RUNDUNGEN Abweichung {:.3}", rd as f64 / ((h - 300) * w) as f64);
    println!("BILD Abweichung {:.3} je Pixel, {} Pixel falsch", diff as f64 / (w * h) as f64, bad);
    println!("GESAMT mittel {:.3} px, größte {:.2} px, Knoten {}", tot / cnt as f64, worst, nodes.len());
}
