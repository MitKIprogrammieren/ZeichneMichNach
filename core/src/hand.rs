//! „Nachzeichnen wie von Hand“: versteht ein Bild ein Stück weit, bevor es
//! nachgezeichnet wird – Hintergrund außen freistellen, feine Linien als Striche,
//! Fotobereiche beruhigen, Text durch echte Schrift ersetzen und Farbverläufe
//! erkennen. Alles lokal, ohne Internet.
//!
//! Ablauf: [`prepare`] (Analysebild, Freistellen, Linien, Fotobereiche) →
//! [`analyze_text`] je Textzeile (die App sucht dazu passende Schriften) →
//! [`finish`] (Farben, Pfade, Text, Verläufe).

use crate::vector::{self, fill_evenodd, flatten, Cmd, Doc, Layer, Opts, Pt, Shape};

/// Schalter des Bereichs „Nachzeichnen wie von Hand“.
#[derive(Clone, Debug, PartialEq)]
pub struct HandOpts {
    pub bg_cut: bool,
    /// Farbabstand für das Freistellen (0…100)
    pub bg_tol: f64,
    /// beim Freistellen auch eingeschlossene Flächen in Hintergrundfarbe entfernen
    pub bg_inner: bool,
    /// Bildart: 0 = automatisch, 1 = Logo/Grafik, 2 = Illustration (viele Farben, Schattierung)
    pub kind: u8,
    /// Illustration mit Kanten-KI: Schattierungsstufen zusammenlegen (0 = aus, 1 = mittel, 2 = stark)
    pub simplify: u8,
    pub lines: bool,
    pub photo: bool,
    pub gradients: bool,
    pub text: bool,
    /// Für den 3D-Druck: nur flache Farben, Mindestbreite, keine Spitzen
    pub print: bool,
    /// Druckbreite des ganzen Bildes in mm
    pub print_width_mm: f64,
    /// schmalste erlaubte Stelle in mm (z. B. 2 Linienbreiten)
    pub print_min_mm: f64,
    /// höchstens so viele Farben (AMS)
    pub print_colors: usize,
    /// spitze Ecken mit diesem Radius abrunden (mm, 0 = aus)
    pub print_round_mm: f64,
    /// Fotobereiche im Druck: 0 = eine Farbe, 1 = ruhige Stufen, 2 = so lassen
    pub print_photo: u8,
    /// feste Filamentfarben (leer = automatisch)
    pub print_palette: Vec<[u8; 3]>,
}

impl Default for HandOpts {
    fn default() -> Self {
        HandOpts {
            bg_cut: true,
            bg_tol: 28.0,
            bg_inner: false,
            kind: 0,
            simplify: 0,
            lines: true,
            photo: true,
            gradients: true,
            text: true,
            print: false,
            print_width_mm: 100.0,
            print_min_mm: 0.8,
            print_colors: 4,
            print_round_mm: 0.2,
            print_photo: 0,
            print_palette: Vec::new(),
        }
    }
}

/// Farbverlauf einer Teilform (Koordinaten im Quellbild).
#[derive(Clone, Debug)]
pub struct Grad {
    pub layer: usize,
    pub sub: usize,
    pub p1: Pt,
    pub p2: Pt,
    pub stops: Vec<(f64, [u8; 3])>,
}

/// Erkannte feine Linie (Koordinaten im Quellbild).
#[derive(Clone, Debug)]
pub struct LineOut {
    pub pts: Vec<Pt>,
    pub closed: bool,
    pub width: f64,
    pub color: [u8; 3],
}

/// Ergebnis der Zusatzschritte, wird an [`Doc`] gehängt.
#[derive(Clone, Debug, Default)]
pub struct HandResult {
    pub grads: Vec<Grad>,
    pub lines: Vec<LineOut>,
    pub texts: usize,
    /// Anteil der Fotobereiche am Bild (0…1)
    pub photo: f64,
    /// als Illustration behandelt (viele Farbflächen statt Logo-Aufbereitung)
    pub illu: bool,
    /// Kantenkarte der Kanten-KI (Analysepixel, 0…1), leer ohne KI
    pub kanten: Vec<f32>,
    /// gewählte Vereinfachung (für Neuberechnungen)
    pub simplify: u8,
    /// Analysebild vor dem Übermalen von Text und Linien (für Verläufe)
    pub orig: Vec<u8>,
    /// Pixel, die zu Text oder Linien gehören und übermalt werden
    pub erase: Vec<bool>,
    /// erkannte Textzeilen und eingesetzte Schrift (für Neuberechnungen)
    pub ocr: Vec<TextLine>,
    pub saved: Vec<TextOut>,
    /// tatsächlich verwendete Farbanzahl
    pub k: usize,
    /// für den 3D-Druck aufbereitet (keine Spaltstriche, nur Flächen)
    pub print: bool,
    /// Bild ist schon flach (Grafik ohne Foto/Muster): Linien, Fotobereiche
    /// und Verläufe werden übersprungen, weil das direkte Nachzeichnen sauberer ist
    pub flat: bool,
}

// ---------------------------------------------------------------------------
// kleine Helfer

fn lum(d: &[u8], p: usize) -> f64 {
    let j = p * 4;
    0.299 * d[j] as f64 + 0.587 * d[j + 1] as f64 + 0.114 * d[j + 2] as f64
}

fn cdist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (dr, dg, db) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    let rm = (a[0] + b[0]) / 2.0;
    ((2.0 + rm / 256.0) * dr * dr + 4.0 * dg * dg + (2.0 + (255.0 - rm) / 256.0) * db * db).sqrt() / 3.0
}

fn px(d: &[u8], p: usize) -> [f64; 3] {
    let j = p * 4;
    [d[j] as f64, d[j + 1] as f64, d[j + 2] as f64]
}

/// Minimum/Maximum in einem Quadrat (trennbar, Radius r).
fn morph(v: &[f32], w: usize, h: usize, r: usize, max: bool) -> Vec<f32> {
    let pick = |a: f32, b: f32| if max { a.max(b) } else { a.min(b) };
    let mut tmp = vec![0f32; w * h];
    for y in 0..h {
        let row = &v[y * w..(y + 1) * w];
        for x in 0..w {
            let (a, b) = (x.saturating_sub(r), (x + r).min(w - 1));
            let mut m = row[a];
            for &q in &row[a + 1..=b] {
                m = pick(m, q);
            }
            tmp[y * w + x] = m;
        }
    }
    let mut out = vec![0f32; w * h];
    for x in 0..w {
        for y in 0..h {
            let (a, b) = (y.saturating_sub(r), (y + r).min(h - 1));
            let mut m = tmp[a * w + x];
            for yy in a + 1..=b {
                m = pick(m, tmp[yy * w + x]);
            }
            out[y * w + x] = m;
        }
    }
    out
}

fn morph_mask(m: &[bool], w: usize, h: usize, r: usize, dilate: bool) -> Vec<bool> {
    let f: Vec<f32> = m.iter().map(|&b| if b { 1.0 } else { 0.0 }).collect();
    morph(&f, w, h, r, dilate).into_iter().map(|v| v > 0.5).collect()
}

/// Übermalte Pixel aus den Nachbarn auffüllen (von außen nach innen).
fn inpaint(d: &mut [u8], w: usize, h: usize, mask: &[bool]) {
    let mut todo: Vec<bool> = mask.to_vec();
    let mut left = todo.iter().filter(|&&b| b).count();
    let mut guard = 0;
    while left > 0 && guard < 400 {
        guard += 1;
        let mut fill: Vec<(usize, [u8; 4])> = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let p = y * w + x;
                if !todo[p] {
                    continue;
                }
                let mut acc = [0u32; 4];
                let mut n = 0u32;
                for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)] {
                    let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                    if xx < 0 || yy < 0 || xx >= w as i64 || yy >= h as i64 {
                        continue;
                    }
                    let q = yy as usize * w + xx as usize;
                    if todo[q] {
                        continue;
                    }
                    for k in 0..4 {
                        acc[k] += d[q * 4 + k] as u32;
                    }
                    n += 1;
                }
                if n >= 2 || (n == 1 && guard > 3) {
                    fill.push((p, [(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8, (acc[3] / n) as u8]));
                }
            }
        }
        if fill.is_empty() {
            break;
        }
        for (p, c) in fill {
            d[p * 4..p * 4 + 4].copy_from_slice(&c);
            todo[p] = false;
            left -= 1;
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Hintergrund außen freistellen

/// Hintergrundfarbe als glatte Fläche über das Bild: c(x, y) = a + bx + cy + dx² + ey² + fxy
/// je Kanal, aus den Randpixeln geschätzt (kleinste Quadrate). Einfarbig ist der Sonderfall.
fn bg_model(d: &[u8], w: usize, h: usize, pts: &[usize]) -> Option<[[f64; 6]; 3]> {
    let (sx, sy) = (2.0 / (w.max(2) - 1) as f64, 2.0 / (h.max(2) - 1) as f64);
    let terms = |p: usize| {
        let (x, y) = ((p % w) as f64 * sx - 1.0, (p / w) as f64 * sy - 1.0);
        [1.0, x, y, x * x, y * y, x * y]
    };
    let mut ata = [[0f64; 6]; 6];
    let mut atb = [[0f64; 6]; 3];
    for &p in pts {
        let t = terms(p);
        let c = px(d, p);
        for i in 0..6 {
            for j in 0..6 {
                ata[i][j] += t[i] * t[j];
            }
            for k in 0..3 {
                atb[k][i] += t[i] * c[k];
            }
        }
    }
    let mut out = [[0f64; 6]; 3];
    for k in 0..3 {
        // Gauß-Elimination mit kleiner Dämpfung (Ränder decken das Innere nur dünn ab)
        let mut m = ata;
        let mut v = atb[k];
        for i in 1..6 {
            m[i][i] += 1e-3 * pts.len() as f64;
        }
        for i in 0..6 {
            let piv = (i..6).max_by(|&a, &b| m[a][i].abs().partial_cmp(&m[b][i].abs()).unwrap())?;
            m.swap(i, piv);
            v.swap(i, piv);
            if m[i][i].abs() < 1e-12 {
                return None;
            }
            for r in i + 1..6 {
                let f = m[r][i] / m[i][i];
                for c in i..6 {
                    m[r][c] -= f * m[i][c];
                }
                v[r] -= f * v[i];
            }
        }
        for i in (0..6).rev() {
            let mut acc = v[i];
            for c in i + 1..6 {
                acc -= m[i][c] * out[k][c];
            }
            out[k][i] = acc / m[i][i];
        }
    }
    Some(out)
}

fn bg_at(m: &[[f64; 6]; 3], w: usize, h: usize, p: usize) -> [f64; 3] {
    let (x, y) = ((p % w) as f64 * 2.0 / (w.max(2) - 1) as f64 - 1.0, (p / w) as f64 * 2.0 / (h.max(2) - 1) as f64 - 1.0);
    let t = [1.0, x, y, x * x, y * y, x * y];
    [0, 1, 2].map(|k| (0..6).map(|i| m[k][i] * t[i]).sum::<f64>())
}

/// Hintergrund entfernen: alles, was vom Rand her zusammenhängend der Hintergrundfarbe
/// entspricht, wird transparent. Die Hintergrundfarbe darf über das Bild verlaufen
/// (Farbverlauf, Vignette, ungleichmäßig ausgeleuchteter Scan). `inner`: auch
/// eingeschlossene Flächen in Hintergrundfarbe entfernen (Inneres von „O“, „A“ …).
/// Rückgabe: entfernter Anteil (0…1); 0, wenn der Rand kein ruhiger Hintergrund ist.
pub fn cut_background(d: &mut [u8], w: usize, h: usize, tol: f64) -> f64 {
    cut_background_ex(d, w, h, tol, false)
}

pub fn cut_background_ex(d: &mut [u8], w: usize, h: usize, tol: f64, inner: bool) -> f64 {
    let n = w * h;
    if n == 0 || w < 3 || h < 3 {
        return 0.0;
    }
    let mut border: Vec<usize> = Vec::new();
    for x in 0..w {
        border.push(x);
        border.push((h - 1) * w + x);
    }
    for y in 1..h - 1 {
        border.push(y * w);
        border.push(y * w + w - 1);
    }
    let opaque: Vec<usize> = border.iter().copied().filter(|&p| d[p * 4 + 3] >= 128).collect();
    if opaque.len() * 2 < border.len() {
        return 0.0; // schon weitgehend transparent
    }
    // zwei Durchgänge: Modell schätzen, Ausreißer (Motiv berührt den Rand) weglassen, neu schätzen
    let Some(mut model) = bg_model(d, w, h, &opaque) else { return 0.0 };
    let inl: Vec<usize> = opaque.iter().copied().filter(|&p| cdist(px(d, p), bg_at(&model, w, h, p)) < tol * 1.5).collect();
    if inl.len() * 10 >= opaque.len() * 6 {
        if let Some(m2) = bg_model(d, w, h, &inl) {
            model = m2;
        }
    }
    // nur freistellen, wenn der Rand wirklich ruhiger Hintergrund ist
    let fits: Vec<usize> = opaque.iter().copied().filter(|&p| cdist(px(d, p), bg_at(&model, w, h, p)) < tol).collect();
    if fits.len() * 10 < opaque.len() * 8 {
        return 0.0;
    }
    // Toleranz an das Rauschen des Hintergrunds anpassen: ein sauberer schwarzer oder weißer
    // Hintergrund (Rauschen klein) darf nicht in fast gleichfarbige Teile des Motivs laufen
    // (schwarzer Controller vor schwarzem Grund)
    let var = fits.iter().map(|&p| cdist(px(d, p), bg_at(&model, w, h, p)).powi(2)).sum::<f64>() / fits.len().max(1) as f64;
    let tol = (4.0 * var.sqrt() + 5.0).clamp(6.0, tol);
    // Schrittweite: zwischen zwei Nachbarn darf sich die Farbe nur wenig ändern – der
    // Hintergrund ist ruhig, der Übergang ins Motiv dagegen ein Sprung (auch dunkel auf dunkel)
    let step = (tol * 0.6).max(3.0);
    if std::env::var_os("ZMN_DEBUG").is_some() {
        eprintln!("    Hintergrund: Rauschen {:.1}, Toleranz {tol:.1}, Schritt {step:.1}", var.sqrt());
    }
    let is_bg = |d: &[u8], p: usize, t: f64| d[p * 4 + 3] < 128 || cdist(px(d, p), bg_at(&model, w, h, p)) < t;
    let mut seen = vec![false; n];
    let mut stack: Vec<usize> = fits;
    for &p in &stack {
        seen[p] = true;
    }
    while let Some(p) = stack.pop() {
        let (x, y) = (p % w, p / w);
        let nb = [
            if x > 0 { Some(p - 1) } else { None },
            if x + 1 < w { Some(p + 1) } else { None },
            if y > 0 { Some(p - w) } else { None },
            if y + 1 < h { Some(p + w) } else { None },
        ];
        for q in nb.into_iter().flatten() {
            if !seen[q] && is_bg(d, q, tol) && (d[q * 4 + 3] < 128 || cdist(px(d, q), px(d, p)) < step) {
                seen[q] = true;
                stack.push(q);
            }
        }
    }
    if inner {
        // eingeschlossene Flächen in Hintergrundfarbe – nur echte Flächen, keine Krümel
        let minsz = (n / 4000).max(12);
        let mut done = seen.clone();
        for s0 in 0..n {
            if done[s0] || !is_bg(d, s0, tol * 0.8) {
                continue;
            }
            let mut comp = vec![s0];
            done[s0] = true;
            let mut i = 0;
            while i < comp.len() {
                let p = comp[i];
                i += 1;
                let (x, y) = (p % w, p / w);
                for q in [
                    if x > 0 { Some(p - 1) } else { None },
                    if x + 1 < w { Some(p + 1) } else { None },
                    if y > 0 { Some(p - w) } else { None },
                    if y + 1 < h { Some(p + w) } else { None },
                ]
                .into_iter()
                .flatten()
                {
                    if !done[q] && is_bg(d, q, tol * 0.8) {
                        done[q] = true;
                        comp.push(q);
                    }
                }
            }
            if comp.len() >= minsz {
                for p in comp {
                    seen[p] = true;
                }
            }
        }
    }
    // Saum entmischen: Randpixel des Motivs sind mit dem Hintergrund vermischt
    // (Kantenglättung, Leuchten, JPEG). Je Pixel die Deckung α zwischen Hintergrund B und
    // Motivfarbe F weiter innen schätzen: α < 0,5 → weg, sonst Farbe ohne Hintergrund-
    // Anteil zurückrechnen. So bleibt kein dunkler (oder heller) Rand stehen.
    let band = ((w.max(h) as f64 / 500.0).round() as usize).clamp(2, 8);
    let dist = {
        // Abstand zum entfernten Bereich (Schachbrett, reicht für ein schmales Band)
        let mut dd = vec![u16::MAX; n];
        let mut q = std::collections::VecDeque::new();
        for p in 0..n {
            if seen[p] {
                dd[p] = 0;
                q.push_back(p);
            }
        }
        while let Some(p) = q.pop_front() {
            let v = dd[p];
            if v as usize > 2 * band + 2 {
                continue;
            }
            let (x, y) = (p % w, p / w);
            for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)] {
                let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                if xx < 0 || yy < 0 || xx >= w as i64 || yy >= h as i64 {
                    continue;
                }
                let r = yy as usize * w + xx as usize;
                if dd[r] == u16::MAX {
                    dd[r] = v + 1;
                    q.push_back(r);
                }
            }
        }
        dd
    };
    let mut cut = seen.clone();
    let src = d.to_vec();
    let mut neu: Vec<(usize, [f64; 3])> = Vec::new();
    for p in 0..n {
        let dv = dist[p] as usize;
        if seen[p] || dv == 0 || dv > band || src[p * 4 + 3] < 128 {
            continue;
        }
        // Motivfarbe: Mittel der Pixel knapp hinter dem Band
        let (x, y) = (p % w, p / w);
        let r = 2 * band;
        let (mut f, mut fn_) = ([0f64; 3], 0f64);
        for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
            for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                let q = yy * w + xx;
                let dq = dist[q] as usize;
                if dq > band && dq <= 2 * band + 1 && src[q * 4 + 3] >= 128 {
                    let c = px(&src, q);
                    for k in 0..3 {
                        f[k] += c[k];
                    }
                    fn_ += 1.0;
                }
            }
        }
        let b = bg_at(&model, w, h, p);
        let c = px(&src, p);
        if fn_ < 1.0 {
            // schmaler Teil ohne Inneres: nur nach Nähe zum Hintergrund entscheiden
            if cdist(c, b) < tol * 1.6 {
                cut[p] = true;
            }
            continue;
        }
        let f = f.map(|v| v / fn_);
        let dir = [f[0] - b[0], f[1] - b[1], f[2] - b[2]];
        let dd2 = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
        if dd2 < 30.0 * 30.0 {
            // Motiv hier kaum vom Hintergrund verschieden – wie bisher
            if cdist(c, b) < tol * 1.6 {
                cut[p] = true;
            }
            continue;
        }
        let a = ((c[0] - b[0]) * dir[0] + (c[1] - b[1]) * dir[1] + (c[2] - b[2]) * dir[2]) / dd2;
        if a < 0.5 {
            cut[p] = true;
        } else if a < 0.98 {
            neu.push((p, [0, 1, 2].map(|k| (b[k] + (c[k] - b[k]) / a).clamp(0.0, 255.0))));
        }
    }
    for (p, c) in neu {
        for k in 0..3 {
            d[p * 4 + k] = c[k].round() as u8;
        }
    }
    // Umriss glätten: kleine Zacken und Krümel der Maske verschwinden (3×3-Mehrheit, zweimal)
    for _ in 0..2 {
        let prev = cut.clone();
        for y in 1..h.saturating_sub(1) {
            for x in 1..w.saturating_sub(1) {
                let p = y * w + x;
                if seen[p] {
                    continue;
                }
                let mut k = 0;
                for yy in y - 1..=y + 1 {
                    for xx in x - 1..=x + 1 {
                        if prev[yy * w + xx] {
                            k += 1;
                        }
                    }
                }
                cut[p] = k >= 5;
            }
        }
    }
    let mut cnt = 0usize;
    for p in 0..n {
        if cut[p] {
            d[p * 4 + 3] = 0;
            cnt += 1;
        }
    }
    cnt as f64 / n as f64
}

// ---------------------------------------------------------------------------
// 2. Feine Linien

fn thin(m: &mut [bool], w: usize, h: usize) {
    // Zhang-Suen-Verdünnung
    let at = |m: &[bool], x: i64, y: i64| -> bool { x >= 0 && y >= 0 && x < w as i64 && y < h as i64 && m[y as usize * w + x as usize] };
    loop {
        let mut changed = false;
        for step in 0..2 {
            let mut del = Vec::new();
            for y in 0..h as i64 {
                for x in 0..w as i64 {
                    if !m[y as usize * w + x as usize] {
                        continue;
                    }
                    let p = [at(m, x, y - 1), at(m, x + 1, y - 1), at(m, x + 1, y), at(m, x + 1, y + 1), at(m, x, y + 1), at(m, x - 1, y + 1), at(m, x - 1, y), at(m, x - 1, y - 1)];
                    let b = p.iter().filter(|&&v| v).count();
                    if !(2..=6).contains(&b) {
                        continue;
                    }
                    let a = (0..8).filter(|&i| !p[i] && p[(i + 1) % 8]).count();
                    if a != 1 {
                        continue;
                    }
                    let (c1, c2) = if step == 0 { (p[0] && p[2] && p[4], p[2] && p[4] && p[6]) } else { (p[0] && p[2] && p[6], p[0] && p[4] && p[6]) };
                    if c1 || c2 {
                        continue;
                    }
                    del.push(y as usize * w + x as usize);
                }
            }
            if !del.is_empty() {
                changed = true;
            }
            for p in del {
                m[p] = false;
            }
        }
        if !changed {
            break;
        }
    }
}

const N8: [(i64, i64); 8] = [(1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1), (0, -1), (1, -1)];

/// Skelett in Ketten zwischen End- und Verzweigungspunkten zerlegen.
/// Knoten über die Kreuzungszahl (Übergänge im 8er-Ring), damit Treppen in
/// schrägen Linien nicht als Verzweigung gelten.
fn node_kind(sk: &[bool], w: usize, h: usize, p: usize) -> u8 {
    let (x, y) = ((p % w) as i64, (p / w) as i64);
    let ring: Vec<bool> = N8.iter().map(|(dx, dy)| {
        let (xx, yy) = (x + dx, y + dy);
        xx >= 0 && yy >= 0 && xx < w as i64 && yy < h as i64 && sk[yy as usize * w + xx as usize]
    }).collect();
    let t = (0..8).filter(|&i| !ring[i] && ring[(i + 1) % 8]).count();
    let cnt = ring.iter().filter(|&&b| b).count();
    if cnt == 0 {
        3 // Einzelpunkt
    } else if t <= 1 {
        1 // Ende
    } else if t >= 3 {
        2 // Verzweigung
    } else {
        0 // Linie
    }
}

fn chains(sk: &[bool], w: usize, h: usize) -> Vec<Vec<usize>> {
    let nbs = |p: usize| -> Vec<usize> {
        let (x, y) = ((p % w) as i64, (p / w) as i64);
        // erst waagrecht/senkrecht, dann schräg
        [(1i64, 0i64), (0, 1), (-1, 0), (0, -1), (1, 1), (-1, 1), (-1, -1), (1, -1)]
            .iter()
            .filter_map(|(dx, dy)| {
                let (xx, yy) = (x + dx, y + dy);
                if xx >= 0 && yy >= 0 && xx < w as i64 && yy < h as i64 && sk[yy as usize * w + xx as usize] {
                    Some(yy as usize * w + xx as usize)
                } else {
                    None
                }
            })
            .collect()
    };
    let kind: Vec<u8> = (0..w * h).map(|p| if sk[p] { node_kind(sk, w, h, p) } else { 255 }).collect();
    let is_node = |p: usize| kind[p] == 1 || kind[p] == 2;
    let mut used = vec![false; w * h];
    let mut out = Vec::new();
    let walk = |start: usize, first: usize, used: &mut Vec<bool>| -> Vec<usize> {
        let mut ch = vec![start, first];
        let mut cur = first;
        while !is_node(cur) {
            used[cur] = true;
            let nx = nbs(cur).into_iter().find(|&q| !used[q] && q != start || (is_node(q) && q != ch[ch.len() - 2] && ch.len() > 3 && q != start));
            match nx {
                Some(q) => {
                    ch.push(q);
                    cur = q;
                }
                None => break,
            }
        }
        ch
    };
    for s in 0..w * h {
        if !sk[s] || !is_node(s) {
            continue;
        }
        used[s] = true;
        for first in nbs(s) {
            if used[first] && !is_node(first) {
                continue;
            }
            if is_node(first) {
                continue; // Knoten direkt neben Knoten: keine Kette
            }
            let ch = walk(s, first, &mut used);
            if ch.len() >= 3 {
                out.push(ch);
            }
        }
    }
    // Ringe ohne Knoten
    for s in 0..w * h {
        if !sk[s] || used[s] || is_node(s) {
            continue;
        }
        let mut ch = vec![s];
        used[s] = true;
        let mut cur = s;
        while let Some(q) = nbs(cur).into_iter().find(|&q| !used[q] && !is_node(q)) {
            used[q] = true;
            ch.push(q);
            cur = q;
        }
        if ch.len() >= 8 {
            ch.push(ch[0]);
            out.push(ch);
        }
    }
    out
}

/// Kurze Seitenäste (Sporne) vom Skelett entfernen, damit Linien nicht zerfallen.
fn prune(sk: &mut [bool], w: usize, h: usize, spur: usize) {
    for _ in 0..3 {
        let mut removed = false;
        for ch in chains(sk, w, h) {
            if ch.len() > spur || ch.first() == ch.last() {
                continue;
            }
            let (a, b) = (ch[0], ch[ch.len() - 1]);
            let (da, db) = (node_kind(sk, w, h, a), node_kind(sk, w, h, b));
            // nur Äste, die an einer Verzweigung hängen und frei enden
            let (end_free, junction) = (da == 1 || db == 1, da == 2 || db == 2);
            if end_free && junction {
                for &p in &ch {
                    if node_kind(sk, w, h, p) != 2 {
                        sk[p] = false;
                    }
                }
                removed = true;
            } else if da == 1 && db == 1 && ch.len() < spur / 2 {
                for &p in &ch {
                    sk[p] = false;
                }
                removed = true;
            }
        }
        if !removed {
            break;
        }
        thin(sk, w, h);
    }
}

fn seg_dist(p: Pt, a: Pt, b: Pt) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    if l2 < 1e-12 {
        return ((p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2)).sqrt();
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0);
    ((p[0] - a[0] - t * dx).powi(2) + (p[1] - a[1] - t * dy).powi(2)).sqrt()
}

#[allow(dead_code)]
fn rdp(a: &[Pt], eps: f64) -> Vec<Pt> {
    if a.len() < 3 {
        return a.to_vec();
    }
    let (mut idx, mut dm) = (0, 0.0);
    for i in 1..a.len() - 1 {
        let d = seg_dist(a[i], a[0], a[a.len() - 1]);
        if d > dm {
            dm = d;
            idx = i;
        }
    }
    if dm > eps {
        let mut l = rdp(&a[..=idx], eps);
        let r = rdp(&a[idx..], eps);
        l.pop();
        l.extend(r);
        l
    } else {
        vec![a[0], a[a.len() - 1]]
    }
}

/// Kreis durch Punkte (algebraisch). Rückgabe: (Mitte, Radius, mittlerer Fehler).
fn fit_circle(p: &[Pt]) -> Option<(Pt, f64, f64)> {
    if p.len() < 6 {
        return None;
    }
    let n = p.len() as f64;
    let (mx, my) = (p.iter().map(|q| q[0]).sum::<f64>() / n, p.iter().map(|q| q[1]).sum::<f64>() / n);
    let (mut suu, mut svv, mut suv, mut suuu, mut svvv, mut suvv, mut svuu) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for q in p {
        let (u, v) = (q[0] - mx, q[1] - my);
        suu += u * u;
        svv += v * v;
        suv += u * v;
        suuu += u * u * u;
        svvv += v * v * v;
        suvv += u * v * v;
        svuu += v * u * u;
    }
    let det = suu * svv - suv * suv;
    if det.abs() < 1e-9 {
        return None;
    }
    let (b1, b2) = (0.5 * (suuu + suvv), 0.5 * (svvv + svuu));
    let uc = (b1 * svv - b2 * suv) / det;
    let vc = (suu * b2 - suv * b1) / det;
    let r = (uc * uc + vc * vc + (suu + svv) / n).sqrt();
    let c = [uc + mx, vc + my];
    let err = p.iter().map(|q| (((q[0] - c[0]).powi(2) + (q[1] - c[1]).powi(2)).sqrt() - r).abs()).sum::<f64>() / n;
    Some((c, r, err))
}

/// Gerades Stück oder Kreisbogen aus dem Skelett.
struct Piece {
    pts: Vec<Pt>,
    len: f64,
    color: [f64; 3],
    width: f64,
}

/// Gerade durch Punkte (Hauptachse). Rückgabe: Anfang, Ende (Projektion), mittlerer Abstand.
fn fit_seg(p: &[Pt]) -> Option<(Pt, Pt, f64)> {
    if p.len() < 2 {
        return None;
    }
    let n = p.len() as f64;
    let (mx, my) = (p.iter().map(|q| q[0]).sum::<f64>() / n, p.iter().map(|q| q[1]).sum::<f64>() / n);
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    for q in p {
        let (u, v) = (q[0] - mx, q[1] - my);
        sxx += u * u;
        syy += v * v;
        sxy += u * v;
    }
    let ang = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let d = [ang.cos(), ang.sin()];
    let (mut t0, mut t1, mut err) = (f64::MAX, f64::MIN, 0.0);
    for q in p {
        let (u, v) = (q[0] - mx, q[1] - my);
        let t = u * d[0] + v * d[1];
        t0 = t0.min(t);
        t1 = t1.max(t);
        err += (u * -d[1] + v * d[0]).abs();
    }
    Some(([mx + d[0] * t0, my + d[1] * t0], [mx + d[0] * t1, my + d[1] * t1], err / n))
}

/// Enden gerader Linien, die nah beieinander liegen, zu einer sauberen Ecke
/// verbinden (Schnittpunkt der beiden Geraden).
fn snap_corners(lines: &mut [LineOut], s: f64) {
    let reach = 9.0 * s;
    let n = lines.len();
    let straight: Vec<bool> = lines.iter().map(|l| l.pts.len() == 2 && !l.closed).collect();
    for i in 0..n {
        if !straight[i] {
            continue;
        }
        for ei in 0..2 {
            let p = lines[i].pts[ei];
            let mut best: Option<(f64, usize, usize, Pt)> = None;
            for j in 0..n {
                if j == i || !straight[j] {
                    continue;
                }
                for ej in 0..2 {
                    let q = lines[j].pts[ej];
                    let d = (p[0] - q[0]).hypot(p[1] - q[1]);
                    if d > reach {
                        continue;
                    }
                    // Schnittpunkt der Geraden
                    let (a0, a1) = (lines[i].pts[0], lines[i].pts[1]);
                    let (b0, b1) = (lines[j].pts[0], lines[j].pts[1]);
                    let (r, t) = ([a1[0] - a0[0], a1[1] - a0[1]], [b1[0] - b0[0], b1[1] - b0[1]]);
                    let den = r[0] * t[1] - r[1] * t[0];
                    let lr = r[0].hypot(r[1]);
                    let lt = t[0].hypot(t[1]);
                    if den.abs() < 0.15 * lr * lt {
                        continue; // fast parallel
                    }
                    let u = ((b0[0] - a0[0]) * t[1] - (b0[1] - a0[1]) * t[0]) / den;
                    let x = [a0[0] + u * r[0], a0[1] + u * r[1]];
                    if (x[0] - p[0]).hypot(x[1] - p[1]) > 1.6 * reach || (x[0] - q[0]).hypot(x[1] - q[1]) > 1.6 * reach {
                        continue;
                    }
                    if best.map(|b| d < b.0).unwrap_or(true) {
                        best = Some((d, j, ej, x));
                    }
                }
            }
            if let Some((_, j, ej, x)) = best {
                lines[i].pts[ei] = x;
                lines[j].pts[ej] = x;
            }
        }
    }
}

/// Feine helle oder dunkle Linien finden. Stücke derselben Geraden werden über
/// Kreuzungen hinweg verbunden, Kreisbögen zu Kreisen ergänzt.
/// Farbe und Breite einer dünnen Linie aus dem Mischbild zurückrechnen.
/// Jeder Pixel ist Untergrund B und Linienfarbe L gemischt: P = B + α·(L − B).
/// Ohne vollständig gedeckten Pixel (keine „Hochebene“ in der Mitte) ist L unbekannt;
/// dann wird von B über die gemessene Mischfarbe hinaus bis an den Farbraumrand
/// verlängert (höchstens 3-fach) – Logo-Linien sind fast immer satt oder dunkel.
/// Die Breite folgt aus der aufsummierten Deckung α.
fn unmix_line(d: &[u8], w: usize, h: usize, ch: &[usize], raw: &[bool], rr: i64, mix: [f64; 3], sc: f64) -> Option<([f64; 3], f64)> {
    // Untergrund: Pixel knapp außerhalb der Linie
    let (mut bsum, mut bn) = ([0f64; 3], 0usize);
    let o = rr + 2;
    for &p in ch.iter().step_by(2) {
        let (x, y) = ((p % w) as i64, (p / w) as i64);
        for (dx, dy) in [(o, 0), (-o, 0), (0, o), (0, -o)] {
            let (xx, yy) = (x + dx, y + dy);
            if xx < 0 || yy < 0 || xx >= w as i64 || yy >= h as i64 {
                continue;
            }
            let q = yy as usize * w + xx as usize;
            if raw[q] || d[q * 4 + 3] < 128 {
                continue;
            }
            let c = px(d, q);
            for k in 0..3 {
                bsum[k] += c[k];
            }
            bn += 1;
        }
    }
    if bn < 8 {
        return None;
    }
    let b = bsum.map(|v| v / bn as f64);
    let dir = [mix[0] - b[0], mix[1] - b[1], mix[2] - b[2]];
    let dl = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if dl < 40.0 {
        return None;
    }
    // Deckung je Pixel im Umfeld (Projektion auf die Richtung B → Mischfarbe)
    let mut seen = std::collections::HashSet::new();
    let (mut asum, mut plateau) = (0f64, 0usize);
    let len = ch.len().max(1) as f64;
    for &p in ch {
        let (x, y) = ((p % w) as i64, (p / w) as i64);
        for dy in -rr..=rr {
            for dx in -rr..=rr {
                let (xx, yy) = (x + dx, y + dy);
                if xx < 0 || yy < 0 || xx >= w as i64 || yy >= h as i64 {
                    continue;
                }
                let q = yy as usize * w + xx as usize;
                if !seen.insert(q) {
                    continue;
                }
                let c = px(d, q);
                let a = ((c[0] - b[0]) * dir[0] + (c[1] - b[1]) * dir[1] + (c[2] - b[2]) * dir[2]) / (dl * dl);
                if a > 0.15 {
                    asum += a.min(1.3);
                }
                if a > 0.92 {
                    plateau += 1;
                }
            }
        }
    }
    // Hochebene breiter als ~1,5 Quellpixel: Linie ist aufgelöst, Mischfarbe stimmt
    let resolved = plateau as f64 / len >= 1.5 * sc.max(1.0);
    let mut t = 1.0f64;
    if !resolved {
        t = 3.0;
        for k in 0..3 {
            if dir[k] < -1e-6 {
                t = t.min(b[k] / -dir[k]);
            } else if dir[k] > 1e-6 {
                t = t.min((255.0 - b[k]) / dir[k]);
            }
        }
        t = t.max(1.0);
    }
    let col = [0, 1, 2].map(|k| (b[k] + t * dir[k]).clamp(0.0, 255.0));
    let width = asum / len / t;
    Some((col, width))
}

/// Rückgabe: Linien (Analysepixel) und Maske zum Übermalen.
pub fn find_lines(d: &[u8], w: usize, h: usize, sc: f64, keep_out: &[bool]) -> (Vec<LineOut>, Vec<bool>) {
    let n = w * h;
    let mut lines = Vec::new();
    let mut short: Vec<bool> = Vec::new();
    let mut erase = vec![false; n];
    if n == 0 {
        return (lines, erase);
    }
    let l: Vec<f32> = (0..n).map(|p| if d[p * 4 + 3] < 128 { 0.0 } else { lum(d, p) as f32 }).collect();
    let r = ((3.0 * sc).round() as usize).clamp(2, 6);
    let open = morph(&morph(&l, w, h, r, false), w, h, r, true);
    let close = morph(&morph(&l, w, h, r, true), w, h, r, false);
    let minlen = (w.min(h) as f64 * 0.05).max(30.0);
    let s = sc.max(0.7);
    let mut all_raw = vec![false; n];
    for bright in [true, false] {
        let mut m: Vec<bool> = (0..n)
            .map(|p| {
                if keep_out.get(p).copied().unwrap_or(false) || d[p * 4 + 3] < 128 {
                    return false;
                }
                let v = if bright { l[p] - open[p] } else { close[p] - l[p] };
                v > 26.0
            })
            .collect();
        let raw = m.clone();
        thin(&mut m, w, h);
        prune(&mut m, w, h, (9.0 * s) as usize);
        // Breite und Farbe je Kette
        let mut segs: Vec<Piece> = Vec::new();
        let mut arcs: Vec<Piece> = Vec::new();
        for ch in chains(&m, w, h) {
            let pts: Vec<Pt> = ch.iter().map(|&p| [(p % w) as f64 + 0.5, (p / w) as f64 + 0.5]).collect();
            let len: f64 = pts.windows(2).map(|q| ((q[1][0] - q[0][0]).powi(2) + (q[1][1] - q[0][1]).powi(2)).sqrt()).sum();
            if len < 10.0 * s {
                continue;
            }
            let rr = r as i64 + 1;
            let mut near = std::collections::HashSet::new();
            let mut col = [0f64; 3];
            for &p in &ch {
                // Farbe der Linie: hellster (bzw. dunkelster) Punkt im Umfeld –
                // der Mittelwert wäre bei dünnen Linien mit dem Untergrund vermischt
                let (x0, y0) = ((p % w) as i64, (p / w) as i64);
                let mut pick = p;
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (xx, yy) = (x0 + dx, y0 + dy);
                        if xx < 0 || yy < 0 || xx >= w as i64 || yy >= h as i64 {
                            continue;
                        }
                        let q = yy as usize * w + xx as usize;
                        if (bright && lum(d, q) > lum(d, pick)) || (!bright && lum(d, q) < lum(d, pick)) {
                            pick = q;
                        }
                    }
                }
                let c = px(d, pick);
                for k in 0..3 {
                    col[k] += c[k] / ch.len() as f64;
                }
                let (x, y) = ((p % w) as i64, (p / w) as i64);
                for dy in -rr..=rr {
                    for dx in -rr..=rr {
                        let (xx, yy) = (x + dx, y + dy);
                        if xx >= 0 && yy >= 0 && xx < w as i64 && yy < h as i64 && raw[yy as usize * w + xx as usize] {
                            near.insert(yy as usize * w + xx as usize);
                        }
                    }
                }
            }
            let mut width = (near.len() as f64 / len.max(1.0)).clamp(1.0, 2.0 * r as f64);
            // Dünne Linien sind im Bild mit dem Untergrund vermischt (Kantenglättung,
            // Verkleinerung): Farbe und Breite entmischen. Untergrund = Saum außerhalb der Linie.
            if let Some((c2, w2)) = unmix_line(d, w, h, &ch, &raw, rr, col, sc) {
                col = c2;
                width = w2.clamp(1.0, 2.0 * r as f64);
            }
            // Kette gierig in Kreisbögen und gerade Stücke zerlegen (eine Kette kann
            // über eine Kreuzung hinweg von einem Kreis in eine Gerade übergehen)
            let np = pts.len();
            let rmax = 0.5 * w.min(h) as f64;
            let rmin = w.min(h) as f64 * 0.02;
            let dbg = std::env::var_os("ZMN_DEBUG_LINES").is_some();
            let mut i = 0;
            while i + 3 < np {
                let alen = |e: usize| pts[i..e].windows(2).map(|q| ((q[1][0] - q[0][0]).powi(2) + (q[1][1] - q[0][1]).powi(2)).sqrt()).sum::<f64>();
                // längster Bogen ab i
                let mut arc_end = i;
                let mut j = i + 8;
                while j <= np {
                    let part = &pts[i..j];
                    let ok = fit_circle(part).map(|c| c.2 < 0.9 * s && c.1 > rmin && c.1 < rmax).unwrap_or(false);
                    let bowed = {
                        let (a0, a1) = (part[0], part[part.len() - 1]);
                        part.iter().map(|q| seg_dist(*q, a0, a1)).fold(0.0, f64::max) > 2.5 * s
                    };
                    if ok && bowed {
                        arc_end = j;
                    } else if !ok && (arc_end > i || j > i + 40) {
                        break;
                    }
                    j += 3;
                }
                // längstes gerades Stück ab i
                let mut seg_end = i;
                let mut j2 = i + 4;
                while j2 <= np {
                    if fit_seg(&pts[i..j2]).map(|f| f.2 < 0.8 * s).unwrap_or(false) {
                        seg_end = j2;
                        j2 += 2;
                    } else {
                        break;
                    }
                }
                if arc_end > seg_end + 4 && alen(arc_end) >= 18.0 * s {
                    if dbg {
                        eprintln!("  bogen {:?}", fit_circle(&pts[i..arc_end]).map(|c| (c.0[0].round(), c.0[1].round(), c.1.round())));
                    }
                    arcs.push(Piece { pts: pts[i..arc_end].to_vec(), len: alen(arc_end), color: col, width });
                    i = arc_end - 1;
                } else if seg_end > i + 3 {
                    let l2 = alen(seg_end);
                    if l2 >= 10.0 * s {
                        segs.push(Piece { pts: pts[i..seg_end].to_vec(), len: l2, color: col, width });
                    }
                    i = seg_end - 1;
                } else {
                    i += 2;
                }
            }
        }
        // gerade Stücke auf derselben Geraden zusammenfassen
        let mut used = vec![false; segs.len()];
        let fits: Vec<Option<(Pt, Pt, f64)>> = segs.iter().map(|sg| fit_seg(&sg.pts)).collect();
        for i in 0..segs.len() {
            if used[i] || fits[i].is_none() {
                continue;
            }
            used[i] = true;
            let mut group = vec![i];
            let mut grew = true;
            while grew {
                grew = false;
                let mut pts: Vec<Pt> = group.iter().flat_map(|&g| segs[g].pts.iter().copied()).collect();
                let (a, b, _) = fit_seg(&pts).unwrap();
                let dl = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt().max(1e-6);
                let dir = [(b[0] - a[0]) / dl, (b[1] - a[1]) / dl];
                for j in 0..segs.len() {
                    if used[j] {
                        continue;
                    }
                    let Some((c, e, _)) = fits[j] else { continue };
                    let el = ((e[0] - c[0]).powi(2) + (e[1] - c[1]).powi(2)).sqrt().max(1e-6);
                    let dj = [(e[0] - c[0]) / el, (e[1] - c[1]) / el];
                    let cosang = (dir[0] * dj[0] + dir[1] * dj[1]).abs();
                    if cosang < (3.0f64).to_radians().cos() {
                        continue;
                    }
                    let off = |q: Pt| ((q[0] - a[0]) * -dir[1] + (q[1] - a[1]) * dir[0]).abs();
                    if off(c) > 2.2 * s || off(e) > 2.2 * s {
                        continue;
                    }
                    // Lücke entlang der Geraden
                    let t = |q: Pt| (q[0] - a[0]) * dir[0] + (q[1] - a[1]) * dir[1];
                    let (tc, te) = (t(c).min(t(e)), t(c).max(t(e)));
                    let gap = if te < 0.0 { -te } else if tc > dl { tc - dl } else { 0.0 };
                    if gap > 70.0 * s {
                        continue;
                    }
                    used[j] = true;
                    group.push(j);
                    pts.extend(segs[j].pts.iter().copied());
                    grew = true;
                }
            }
            let pts: Vec<Pt> = group.iter().flat_map(|&g| segs[g].pts.iter().copied()).collect();
            let total: f64 = group.iter().map(|&g| segs[g].len).sum();
            if total < 14.0 * s {
                continue;
            }
            let (a, b, err) = fit_seg(&pts).unwrap();
            if err > 1.4 * s {
                continue;
            }
            let k = group.len() as f64;
            let width = group.iter().map(|&g| segs[g].width).sum::<f64>() / k;
            let col = [0, 1, 2].map(|c| group.iter().map(|&g| segs[g].color[c]).sum::<f64>() / k);
            lines.push(LineOut { pts: vec![a, b], closed: false, width, color: col.map(|v| v.round() as u8) });
            short.push(total < minlen);
        }
        // Kreisbögen mit gleichem Kreis zusammenfassen
        let circs: Vec<Option<(Pt, f64, f64)>> = arcs.iter().map(|a| fit_circle(&a.pts)).collect();
        let mut used = vec![false; arcs.len()];
        for i in 0..arcs.len() {
            let Some((c0, r0, _)) = circs[i] else { continue };
            if used[i] {
                continue;
            }
            used[i] = true;
            let mut group = vec![i];
            for j in i + 1..arcs.len() {
                if let Some((c1, r1, _)) = circs[j] {
                    if !used[j] && ((c1[0] - c0[0]).powi(2) + (c1[1] - c0[1]).powi(2)).sqrt() < 0.12 * r0 + 2.0 && (r1 - r0).abs() < 0.08 * r0 + 1.5 {
                        used[j] = true;
                        group.push(j);
                    }
                }
            }
            let pts: Vec<Pt> = group.iter().flat_map(|&g| arcs[g].pts.iter().copied()).collect();
            let Some((c, rad, err)) = fit_circle(&pts) else { continue };
            if err > 1.2 * s {
                continue;
            }
            // abgedeckte Winkel (in 10°-Schritten)
            let mut bins = [false; 36];
            for q in &pts {
                let a = (q[1] - c[1]).atan2(q[0] - c[0]);
                let b = (((a + std::f64::consts::PI) / std::f64::consts::TAU * 36.0) as usize).min(35);
                bins[b] = true;
            }
            let cover = bins.iter().filter(|&&b| b).count();
            let total: f64 = group.iter().map(|&g| arcs[g].len).sum();
            if total < 14.0 * s {
                continue;
            }
            let is_short = total < minlen;
            let k = group.len() as f64;
            let width = group.iter().map(|&g| arcs[g].width).sum::<f64>() / k;
            let col = [0, 1, 2].map(|cc| group.iter().map(|&g| arcs[g].color[cc]).sum::<f64>() / k).map(|v| v.round() as u8);
            if cover >= 22 {
                // ganzer Kreis
                let pts: Vec<Pt> = (0..96).map(|kk| {
                    let t = kk as f64 / 96.0 * std::f64::consts::TAU;
                    [c[0] + rad * t.cos(), c[1] + rad * t.sin()]
                }).collect();
                lines.push(LineOut { pts, closed: true, width, color: col });
                short.push(is_short);
            } else {
                // Bogen über die abgedeckten Winkel (größter zusammenhängender Bereich)
                let mut best = (0usize, 0usize);
                for st in 0..36 {
                    if !bins[st] || bins[(st + 35) % 36] {
                        continue;
                    }
                    let mut len = 0;
                    while len < 36 && bins[(st + len) % 36] {
                        len += 1;
                    }
                    if len > best.1 {
                        best = (st, len);
                    }
                }
                if best.1 == 0 {
                    continue;
                }
                let a0 = -std::f64::consts::PI + best.0 as f64 / 36.0 * std::f64::consts::TAU;
                let a1 = a0 + best.1 as f64 / 36.0 * std::f64::consts::TAU;
                let steps = (best.1 * 3).max(6);
                let pts: Vec<Pt> = (0..=steps).map(|kk| {
                    let t = a0 + (a1 - a0) * kk as f64 / steps as f64;
                    [c[0] + rad * t.cos(), c[1] + rad * t.sin()]
                }).collect();
                lines.push(LineOut { pts, closed: false, width, color: col });
                short.push(is_short);
            }
        }
        for p in 0..n {
            if raw[p] {
                all_raw[p] = true;
            }
        }
    }
    // kurze Stücke nur behalten, wenn sie an ein längeres Liniennetz anschließen
    // (z. B. kurze Kanten einer Umrandung); einzelne kurze Striche sind meist Störungen
    {
        let near = |a: &LineOut, b: &LineOut| -> bool {
            let ends = |l: &LineOut| if l.closed { Vec::new() } else { vec![l.pts[0], l.pts[l.pts.len() - 1]] };
            ends(a).iter().any(|p| b.pts.windows(2).any(|q| seg_dist(*p, q[0], q[1]) < 7.0 * s))
                || ends(b).iter().any(|p| a.pts.windows(2).any(|q| seg_dist(*p, q[0], q[1]) < 7.0 * s))
        };
        let mut keep: Vec<bool> = short.iter().map(|&x| !x).collect();
        let mut grew = true;
        while grew {
            grew = false;
            for i in 0..lines.len() {
                if keep[i] {
                    continue;
                }
                if (0..lines.len()).any(|j| keep[j] && near(&lines[i], &lines[j])) {
                    keep[i] = true;
                    grew = true;
                }
            }
        }
        let mut k = 0;
        lines.retain(|_| {
            k += 1;
            keep[k - 1]
        });
    }
    snap_corners(&mut lines, s);
    // übermalen: Linienpixel in der Nähe der gefundenen Linien
    let mut cov = vec![0f32; n];
    for ln in &lines {
        stroke_line(&mut cov, w, h, &ln.pts, ln.closed, ln.width + 4.0 * s, 1);
    }
    let grown = morph_mask(&all_raw, w, h, 1, true);
    for p in 0..n {
        erase[p] = cov[p] > 0.0 && grown[p];
    }
    (lines, erase)
}

// ---------------------------------------------------------------------------
// 3. Fotobereiche beruhigen

/// Unruhige, großflächige Bereiche (Fotos, Muster) finden und kantenerhaltend glätten.
/// Rückgabe: Anteil der Fotobereiche.
pub fn calm_photo(d: &mut Vec<u8>, w: usize, h: usize, sc: f64) -> (f64, Vec<bool>) {
    calm_photo_ex(d, w, h, sc, false)
}

/// `loose`: für den Druck großzügiger – erfasst auch ruhigere Fotobereiche und
/// schließt Lücken dazwischen.
pub fn calm_photo_ex(d: &mut Vec<u8>, w: usize, h: usize, sc: f64, loose: bool) -> (f64, Vec<bool>) {
    let n = w * h;
    if n == 0 {
        return (0.0, Vec::new());
    }
    let l: Vec<f64> = (0..n).map(|p| lum(d, p)).collect();
    // Kantenpixel
    let mut e = vec![0u32; n];
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let p = y * w + x;
            let g = (l[p + 1] - l[p - 1]).abs() + (l[p + w] - l[p - w]).abs();
            if g > 10.0 && d[p * 4 + 3] >= 128 {
                e[p] = 1;
            }
        }
    }
    // Summentabelle
    let mut s = vec![0u32; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0u32;
        for x in 0..w {
            row += e[y * w + x];
            s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + row;
        }
    }
    let r = ((10.0 * sc).round() as usize).max(4);
    let mut busy = vec![false; n];
    let mut loose_m = vec![false; n];
    for y in 0..h {
        for x in 0..w {
            let (x0, y0, x1, y1) = (x.saturating_sub(r), y.saturating_sub(r), (x + r + 1).min(w), (y + r + 1).min(h));
            let cnt = s[y1 * (w + 1) + x1] + s[y0 * (w + 1) + x0] - s[y0 * (w + 1) + x1] - s[y1 * (w + 1) + x0];
            let area = ((x1 - x0) * (y1 - y0)) as f64;
            let frac_e = cnt as f64 / area;
            busy[y * w + x] = frac_e > 0.38 && d[(y * w + x) * 4 + 3] >= 128;
            loose_m[y * w + x] = frac_e > 0.2 && d[(y * w + x) * 4 + 3] >= 128;
        }
    }
    // schmale Bereiche (Schrift) herausnehmen: Öffnen
    let k = ((14.0 * sc).round() as usize).max(5);
    let mut busy = morph_mask(&morph_mask(&busy, w, h, k, false), w, h, k + 2, true);
    if loose {
        // großzügiger: ruhigere Fotobereiche und Lücken dazu – aber nur Pixel, deren
        // Helligkeit zum Foto passt (das Motiv, z. B. eine Goldfläche, bleibt außen vor)
        let ldat: Vec<f64> = (0..n).map(|p| lum(d, p)).collect();
        let mut v: Vec<f64> = (0..n).filter(|&p| busy[p]).map(|p| ldat[p]).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        if !v.is_empty() {
            let (lo, hi) = (v[v.len() / 20], v[v.len() * 19 / 20]);
            let open_l = morph_mask(&morph_mask(&loose_m, w, h, k, false), w, h, k + 2, true);
            let joined: Vec<bool> = (0..n).map(|p| busy[p] || open_l[p]).collect();
            let closed = morph_mask(&morph_mask(&joined, w, h, 3 * k, true), w, h, 3 * k, false);
            for p in 0..n {
                if closed[p] && !busy[p] && ldat[p] >= lo - 10.0 && ldat[p] <= hi + 10.0 && d[p * 4 + 3] >= 128 {
                    busy[p] = true;
                }
            }
        }
    }
    let frac = busy.iter().filter(|&&b| b).count() as f64 / n as f64;
    if frac < 0.01 {
        return (0.0, Vec::new());
    }
    // innerhalb der Fotobereiche stark weichzeichnen (nur Fotopixel mitteln,
    // damit nichts vom Motiv hineinblutet) – es bleiben weiche Verläufe
    let rb = ((9.0 * sc).round() as usize).max(4);
    let mut cur = d.clone();
    let wts: Vec<f32> = busy.iter().map(|&b| if b { 1.0 } else { 0.0 }).collect();
    let mut acc: Vec<[f32; 4]> = (0..n).map(|p| {
        let k = wts[p];
        [cur[p * 4] as f32 * k, cur[p * 4 + 1] as f32 * k, cur[p * 4 + 2] as f32 * k, k]
    }).collect();
    for _ in 0..3 {
        acc = box_blur4(&acc, w, h, rb);
    }
    for p in 0..n {
        if busy[p] && acc[p][3] > 1e-4 {
            let b = [0, 1, 2].map(|k| acc[p][k] / acc[p][3]);
            // starke Kontraste (Schrift, Lichter) bleiben, Muster und Rauschen gehen
            let lb = 0.299 * b[0] + 0.587 * b[1] + 0.114 * b[2];
            if (l[p] as f32 - lb).abs() > 48.0 {
                continue;
            }
            for k in 0..3 {
                cur[p * 4 + k] = b[k].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    *d = cur;
    (frac, busy)
}

/// Pixel an scharfen, kontrastreichen Kanten samt kleiner Umgebung (Schrift, Linien).
fn sharp_mask(d: &[u8], w: usize, h: usize, sc: f64) -> Vec<bool> {
    let n = w * h;
    let mut m = vec![false; n];
    if w < 3 || h < 3 {
        return m;
    }
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let p = y * w + x;
            let c = lum(d, p);
            let g = (lum(d, p + 1) - c).abs().max((lum(d, p - 1) - c).abs()).max((lum(d, p + w) - c).abs()).max((lum(d, p - w) - c).abs());
            if g > 70.0 {
                m[p] = true;
            }
        }
    }
    // dünne Teile (Buchstaben) ganz einschließen: um Strichbreite erweitern
    let r = ((3.0 * sc).round() as usize).max(2);
    let grown = morph_mask(&m, w, h, r, true);
    // nur dort, wo es heller oder dunkler als das Umfeld ist (keine breiten Säume)
    grown
}

/// Fotobereiche für den Druck vereinfachen: 0 = eine Farbe, 1 = drei ruhige Stufen.
fn simplify_photo(d: &mut [u8], busy: &[bool], mode: u8) {
    let idx: Vec<usize> = (0..busy.len()).filter(|&p| busy[p] && d[p * 4 + 3] >= 128).collect();
    if idx.is_empty() {
        return;
    }
    let med = |ps: &[usize]| -> [u8; 3] {
        let mut c = [0u8; 3];
        for k in 0..3 {
            let mut v: Vec<u8> = ps.iter().map(|&p| d[p * 4 + k]).collect();
            v.sort_unstable();
            c[k] = v[v.len() / 2];
        }
        c
    };
    if mode == 0 {
        // eine Farbe: eher dunkel (unteres Viertel der Helligkeit), Fotos wirken sonst verwaschen
        let mut by_l: Vec<(f64, usize)> = idx.iter().map(|&p| (lum(d, p), p)).collect();
        by_l.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        let q: Vec<usize> = by_l[by_l.len() / 8..(by_l.len() * 3 / 8).max(by_l.len() / 8 + 1)].iter().map(|x| x.1).collect();
        let c = med(&q);
        for &p in &idx {
            d[p * 4..p * 4 + 3].copy_from_slice(&c);
        }
        return;
    }
    // drei Helligkeitsstufen (Drittel nach Helligkeit), je Stufe der Mittelton
    let mut by_l: Vec<(f64, usize)> = idx.iter().map(|&p| (lum(d, p), p)).collect();
    by_l.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let third = by_l.len() / 3;
    let bands: Vec<Vec<usize>> = vec![
        by_l[..third].iter().map(|x| x.1).collect(),
        by_l[third..2 * third].iter().map(|x| x.1).collect(),
        by_l[2 * third..].iter().map(|x| x.1).collect(),
    ];
    let cols: Vec<[u8; 3]> = bands.iter().map(|b| if b.is_empty() { [0, 0, 0] } else { med(b) }).collect();
    for (bi, b) in bands.iter().enumerate() {
        for &p in b {
            d[p * 4..p * 4 + 3].copy_from_slice(&cols[bi]);
        }
    }
}

/// Kastenfilter (trennbar, Summen über gleitendes Fenster).
fn box_blur4(v: &[[f32; 4]], w: usize, h: usize, r: usize) -> Vec<[f32; 4]> {
    let mut tmp = vec![[0f32; 4]; w * h];
    for y in 0..h {
        let mut s = [0f32; 4];
        for x in 0..=r.min(w - 1) {
            for k in 0..4 {
                s[k] += v[y * w + x][k];
            }
        }
        for x in 0..w {
            tmp[y * w + x] = s;
            if x + r + 1 < w {
                for k in 0..4 {
                    s[k] += v[y * w + x + r + 1][k];
                }
            }
            if x >= r {
                for k in 0..4 {
                    s[k] -= v[y * w + x - r][k];
                }
            }
        }
    }
    let mut out = vec![[0f32; 4]; w * h];
    for x in 0..w {
        let mut s = [0f32; 4];
        for y in 0..=r.min(h - 1) {
            for k in 0..4 {
                s[k] += tmp[y * w + x][k];
            }
        }
        for y in 0..h {
            out[y * w + x] = s;
            if y + r + 1 < h {
                for k in 0..4 {
                    s[k] += tmp[(y + r + 1) * w + x][k];
                }
            }
            if y >= r {
                for k in 0..4 {
                    s[k] -= tmp[(y - r) * w + x][k];
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 4. Text

/// Eine erkannte Textzeile (Rechteck im Quellbild: x0, y0, x1, y1).
#[derive(Clone, Debug)]
pub struct TextLine {
    pub text: String,
    pub bbox: [f64; 4],
}

/// Ein Zeichen (oder mehrere zusammenhängende) mit seiner Tintenmaske.
#[derive(Clone, Debug)]
pub struct TextSeg {
    pub chars: String,
    /// Tintenrechteck im Quellbild
    pub ink: [f64; 4],
    pub mw: usize,
    pub mh: usize,
    pub mask: Vec<bool>,
}

#[derive(Clone, Debug)]
pub struct TextAnalysis {
    pub line: TextLine,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    /// gefunden: ein Abschnitt je sichtbarem Zeichen; sonst die ganze Zeile als ein Abschnitt
    pub segs: Vec<TextSeg>,
    pub per_char: bool,
    /// Zeichen der Zeile (ohne Leerzeichen)
    pub chars: Vec<char>,
    /// Tintenmaske der ganzen Zeile (Analysepixel) mit Lage im Analysebild
    pub lmask: Vec<bool>,
    pub lw: usize,
    pub lh: usize,
    pub lx: usize,
    pub ly: usize,
    pub sc: f64,
    /// feine Zerlegung in Spaltenbereiche (Bausteine; ein Zeichen kann mehrere umfassen)
    pub atoms: Vec<(usize, usize)>,
    /// Maske der ganzen Zeile (Analysepixel, global)
    pub erase: Vec<usize>,
}

/// Fertige Schrift einer Zeile (Umrisse im Quellbild).
#[derive(Clone, Debug)]
pub struct TextOut {
    pub line: TextLine,
    pub color: [u8; 3],
    pub shapes: Vec<Shape>,
    pub erase: Vec<usize>,
}

/// Tintenpixel einer Textzeile bestimmen und in Zeichen zerlegen.
pub fn analyze_text(doc: &Doc, line: &TextLine) -> Option<TextAnalysis> {
    let (w, h, sc) = (doc.w, doc.h, doc.sc);
    let d = &doc.data;
    let pad = 3.0;
    let x0 = ((line.bbox[0] * sc - pad).floor().max(0.0)) as usize;
    let y0 = ((line.bbox[1] * sc - pad).floor().max(0.0)) as usize;
    let x1 = ((line.bbox[2] * sc + pad).ceil() as usize).min(w);
    let y1 = ((line.bbox[3] * sc + pad).ceil() as usize).min(h);
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        return None;
    }
    let (bw, bh) = (x1 - x0, y1 - y0);
    let idx = |x: usize, y: usize| (y0 + y) * w + x0 + x;
    // zwei Farben (dunkel/hell) per k-Means
    let mut c = [[0f64; 3], [255.0; 3]];
    {
        let mut lo = (f64::MAX, [0f64; 3]);
        let mut hi = (f64::MIN, [0f64; 3]);
        for y in 0..bh {
            for x in 0..bw {
                let p = idx(x, y);
                let v = lum(d, p);
                if v < lo.0 {
                    lo = (v, px(d, p));
                }
                if v > hi.0 {
                    hi = (v, px(d, p));
                }
            }
        }
        c[0] = lo.1;
        c[1] = hi.1;
    }
    let mut lab = vec![0u8; bw * bh];
    for _ in 0..8 {
        let mut acc = [[0f64; 4]; 2];
        for y in 0..bh {
            for x in 0..bw {
                let p = idx(x, y);
                let q = px(d, p);
                let k = if cdist(q, c[0]) <= cdist(q, c[1]) { 0 } else { 1 };
                lab[y * bw + x] = k as u8;
                for j in 0..3 {
                    acc[k][j] += q[j];
                }
                acc[k][3] += 1.0;
            }
        }
        for k in 0..2 {
            if acc[k][3] > 0.0 {
                c[k] = [acc[k][0] / acc[k][3], acc[k][1] / acc[k][3], acc[k][2] / acc[k][3]];
            }
        }
    }
    if cdist(c[0], c[1]) < 20.0 {
        return None; // kein Kontrast
    }
    // Textklasse: die mit weniger Randpixeln
    let mut border = [0usize; 2];
    for x in 0..bw {
        border[lab[x] as usize] += 1;
        border[lab[(bh - 1) * bw + x] as usize] += 1;
    }
    for y in 0..bh {
        border[lab[y * bw] as usize] += 1;
        border[lab[y * bw + bw - 1] as usize] += 1;
    }
    let tk = if border[0] <= border[1] { 0u8 } else { 1u8 };
    let mut m: Vec<bool> = lab.iter().map(|&v| v == tk).collect();
    // Splitter entfernen: winzige Teile, große Randflächen und kleine Randstücke
    // außerhalb des Schriftbands (z. B. Kanten von Nachbarformen in der Box)
    {
        let mut seen = vec![false; bw * bh];
        let mut comps: Vec<(Vec<usize>, usize, usize, bool)> = Vec::new(); // Pixel, oben, unten, berührt Rand
        for s in 0..bw * bh {
            if !m[s] || seen[s] {
                continue;
            }
            let mut comp = vec![s];
            seen[s] = true;
            let mut i = 0;
            while i < comp.len() {
                let p = comp[i];
                i += 1;
                let (x, y) = (p % bw, p / bw);
                let nb = [if x > 0 { Some(p - 1) } else { None }, if x + 1 < bw { Some(p + 1) } else { None }, if y > 0 { Some(p - bw) } else { None }, if y + 1 < bh { Some(p + bw) } else { None }];
                for q in nb.into_iter().flatten() {
                    if m[q] && !seen[q] {
                        seen[q] = true;
                        comp.push(q);
                    }
                }
            }
            let touches = comp.iter().any(|&p| p % bw == 0 || p % bw == bw - 1 || p / bw == 0 || p / bw == bh - 1);
            let top = comp.iter().map(|&p| p / bw).min().unwrap_or(0);
            let bot = comp.iter().map(|&p| p / bw).max().unwrap_or(0) + 1;
            comps.push((comp, top, bot, touches));
        }
        // Schriftband aus den großen Teilen (Höhe ≥ 45 % der höchsten)
        let hmax = comps.iter().map(|c| c.2 - c.1).max().unwrap_or(0);
        let big: Vec<&(Vec<usize>, usize, usize, bool)> = comps.iter().filter(|c| (c.2 - c.1) * 100 >= hmax * 45 && !c.3).collect();
        let (bt, bb) = if big.is_empty() { (0, bh) } else { (big.iter().map(|c| c.1).min().unwrap(), big.iter().map(|c| c.2).max().unwrap()) };
        let band = (bb - bt).max(1);
        for (comp, top, bot, touches) in comps {
            let h = bot - top;
            let small = h * 2 < band;
            let outside = bot <= bt + band / 5 || top + band / 5 >= bb;
            let drop = comp.len() < 6 || (touches && comp.len() > bw * bh / 4) || (touches && small && outside) || (touches && h * 4 < band);
            if drop {
                for p in comp {
                    m[p] = false;
                }
            }
        }
    }
    if let Some(dir) = std::env::var_os("ZMN_DEBUG_DIR") {
        let mut pgm = format!("P5 {bw} {bh} 255\n").into_bytes();
        pgm.extend(m.iter().map(|&b| if b { 255u8 } else { 0 }));
        let name: String = line.text.chars().filter(|c| c.is_alphanumeric()).collect();
        let _ = std::fs::write(std::path::Path::new(&dir).join(format!("maske-{name}.pgm")), pgm);
    }
    // Spaltenprojektion
    let cols: Vec<bool> = (0..bw).map(|x| (0..bh).any(|y| m[y * bw + x])).collect();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut x = 0;
    while x < bw {
        if cols[x] {
            let s = x;
            while x < bw && cols[x] {
                x += 1;
            }
            runs.push((s, x));
        } else {
            x += 1;
        }
    }
    if runs.is_empty() {
        return None;
    }
    let chars: Vec<char> = line.text.chars().filter(|c| !c.is_whitespace()).collect();
    // feine Zerlegung: an dünnen Stellen (lokale Minima der Spaltenfüllung) trennen.
    // Das zerschneidet auch mal ein O – die Schriftsuche setzt die Teile wieder zusammen.
    let colcnt: Vec<usize> = (0..bw).map(|x| (0..bh).filter(|&y| m[y * bw + x]).count()).collect();
    let line_h = {
        let rows: Vec<usize> = (0..bh).filter(|&y| (0..bw).any(|x| m[y * bw + x])).collect();
        if rows.is_empty() { bh } else { rows[rows.len() - 1] - rows[0] + 1 }
    };
    let mut atoms: Vec<(usize, usize)> = Vec::new();
    let minw = (line_h / 7).max(2);
    for &(a, b) in &runs {
        let mut start = a;
        let mut x = a + minw;
        while x + minw < b {
            let c = colcnt[x];
            let (wa, wb) = (x.saturating_sub(minw).max(a), (x + minw + 1).min(b));
            let wmin = colcnt[wa..wb].iter().copied().min().unwrap_or(c);
            let wmax = colcnt[wa..wb].iter().copied().max().unwrap_or(c);
            // nur echte Täler: tiefste Stelle im Umfeld, deutlich unter den Nachbarn
            if c == wmin && (c as f64) <= line_h as f64 * 0.2 && (c as f64) * 1.8 <= wmax as f64 {
                atoms.push((start, x));
                start = x;
                x += minw;
            } else {
                x += 1;
            }
        }
        atoms.push((start, b));
    }
    // zu viele Abschnitte: kleinste Lücken schließen
    while runs.len() > chars.len() && runs.len() > 1 {
        let (i, _) = runs.windows(2).enumerate().map(|(i, r)| (i, r[1].0 - r[0].1)).min_by_key(|x| x.1).unwrap();
        runs[i].1 = runs[i + 1].1;
        runs.remove(i + 1);
    }
    // Zeichen auf die Abschnitte verteilen (berührende Buchstaben bilden einen
    // gemeinsamen Abschnitt): dynamische Zuordnung nach geschätzter Breite
    let est = |c: char| -> f64 {
        match c {
            'I' | 'i' | 'l' | '1' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' | 'j' => 0.3,
            'M' | 'W' | 'm' | 'w' | '@' => 0.9,
            'r' | 't' | 'f' | 'J' => 0.45,
            _ => 0.62,
        }
    };
    let nr = runs.len();
    let nc = chars.len();
    let tot_r: f64 = runs.iter().map(|r| (r.1 - r.0) as f64).sum();
    let tot_c: f64 = chars.iter().map(|&c| est(c)).sum();
    let mut groups: Vec<(usize, usize)> = Vec::new(); // Zeichenbereich je Abschnitt
    if nc >= nr && nr > 0 && tot_r > 0.0 && tot_c > 0.0 {
        let inf = f64::MAX / 4.0;
        let mut dp = vec![vec![inf; nr + 1]; nc + 1];
        let mut from = vec![vec![0usize; nr + 1]; nc + 1];
        dp[0][0] = 0.0;
        for j in 1..=nr {
            let rw = (runs[j - 1].1 - runs[j - 1].0) as f64 / tot_r;
            for i in j..=nc {
                let mut cw = 0.0;
                for a in (j - 1..i).rev() {
                    cw += est(chars[a]) / tot_c;
                    if dp[a][j - 1] >= inf {
                        continue;
                    }
                    let c = dp[a][j - 1] + (rw - cw).powi(2) / rw.max(0.01);
                    if c < dp[i][j] {
                        dp[i][j] = c;
                        from[i][j] = a;
                    }
                }
            }
        }
        let mut i = nc;
        for j in (1..=nr).rev() {
            let a = from[i][j];
            groups.push((a, i));
            i = a;
        }
        groups.reverse();
    } else {
        runs = vec![(runs[0].0, runs[runs.len() - 1].1)];
        groups.push((0, nc));
    }
    let per_char = groups.iter().all(|g| g.1 - g.0 == 1);
    let cut = |a: usize, b: usize| -> Option<TextSeg> {
        let (mut ya, mut yb) = (bh, 0);
        for y in 0..bh {
            if (a..b).any(|x| m[y * bw + x]) {
                ya = ya.min(y);
                yb = yb.max(y + 1);
            }
        }
        if yb <= ya {
            return None;
        }
        let (mw, mh) = (b - a, yb - ya);
        let mut mask = vec![false; mw * mh];
        for y in 0..mh {
            for x in 0..mw {
                mask[y * mw + x] = m[(ya + y) * bw + a + x];
            }
        }
        let ink = [(x0 + a) as f64 / sc, (y0 + ya) as f64 / sc, (x0 + b) as f64 / sc, (y0 + yb) as f64 / sc];
        Some(TextSeg { chars: String::new(), ink, mw, mh, mask })
    };
    let mut segs = Vec::new();
    for (ri, &(a, b)) in runs.iter().enumerate() {
        if let Some(mut sg) = cut(a, b) {
            let g = groups[ri];
            sg.chars = chars[g.0..g.1].iter().collect();
            segs.push(sg);
        }
    }
    // zu übermalende Pixel: Tinte etwas erweitert
    let grown = morph_mask(&m, bw, bh, 2, true);
    let erase: Vec<usize> = (0..bw * bh).filter(|&p| grown[p]).map(|p| idx(p % bw, p / bw)).collect();
    let tc = c[tk as usize];
    let bc = c[1 - tk as usize];
    Some(TextAnalysis {
        line: line.clone(),
        fg: [tc[0] as u8, tc[1] as u8, tc[2] as u8],
        bg: [bc[0] as u8, bc[1] as u8, bc[2] as u8],
        segs,
        per_char,
        chars,
        lmask: m.clone(),
        lw: bw,
        lh: bh,
        lx: x0,
        ly: y0,
        sc,
        atoms,
        erase,
    })
}

/// Polygone (in Maskenpixeln) rastern und mit der Maske vergleichen.
/// Wert 0…1: F-Maß aus Genauigkeit und Abdeckung mit 1 Pixel Toleranz –
/// so werden auch dünne Schriften fair bewertet.
pub fn mask_iou(mask: &[bool], mw: usize, mh: usize, polys: &[Vec<Pt>]) -> f64 {
    let mut cov = vec![0f32; mw * mh];
    fill_evenodd(&mut cov, mw, mh, polys, 2);
    let g: Vec<bool> = cov.iter().map(|&v| v >= 0.5).collect();
    let dil = |m: &[bool]| -> Vec<bool> {
        let mut o = m.to_vec();
        for y in 0..mh {
            for x in 0..mw {
                if m[y * mw + x] {
                    continue;
                }
                let mut hit = false;
                for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
                    let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                    if xx >= 0 && yy >= 0 && xx < mw as i64 && yy < mh as i64 && m[yy as usize * mw + xx as usize] {
                        hit = true;
                        break;
                    }
                }
                o[y * mw + x] = hit;
            }
        }
        o
    };
    let (dm, dg) = (dil(mask), dil(&g));
    let (mut gp, mut gin, mut mp, mut min_) = (0usize, 0usize, 0usize, 0usize);
    for p in 0..mw * mh {
        if g[p] {
            gp += 1;
            if dm[p] {
                gin += 1;
            }
        }
        if mask[p] {
            mp += 1;
            if dg[p] {
                min_ += 1;
            }
        }
    }
    if gp == 0 || mp == 0 {
        return 0.0;
    }
    let (pr, rc) = (gin as f64 / gp as f64, min_ as f64 / mp as f64);
    if pr + rc <= 0.0 {
        0.0
    } else {
        // etwas strenger als das reine F-Maß, damit Unterschiede deutlicher werden
        (2.0 * pr * rc / (pr + rc)).powi(2)
    }
}

// ---------------------------------------------------------------------------
// Ablauf

/// Ist das Bild eine flache Grafik? (wenige Pixel mit leichten Helligkeitsänderungen –
/// Fotos, Muster und Verläufe haben viele)
pub fn is_flat(d: &[u8], w: usize, h: usize) -> bool {
    if w < 3 || h < 3 {
        return true;
    }
    let (mut busy, mut tot) = (0usize, 0usize);
    for y in 0..h - 1 {
        for x in 0..w - 1 {
            let p = y * w + x;
            if d[p * 4 + 3] < 128 {
                continue;
            }
            tot += 1;
            let g = (lum(d, p + 1) - lum(d, p)).abs() + (lum(d, p + w) - lum(d, p)).abs();
            if g > 4.0 {
                busy += 1;
            }
        }
    }
    tot > 0 && (busy as f64) < 0.15 * tot as f64
}

/// Schalter für ein flaches Bild: nur, was dort hilft.
fn effective(h: &HandOpts, flat: bool) -> HandOpts {
    if !flat {
        return h.clone();
    }
    HandOpts { lines: false, photo: false, gradients: false, ..h.clone() }
}

/// Stufe A: Analysebild, Freistellen, feine Linien.
/// `text_boxes`: Rechtecke erkannter Texte (Quellbild), dort keine Linien suchen.
/// Danach kann die App für jede Textzeile [`analyze_text`] aufrufen.
pub fn prepare(doc: &mut Doc, o: &Opts, h: &HandOpts, text_boxes: &[[f64; 4]]) {
    doc.rasterize(o);
    let (w, hh, sc) = (doc.w, doc.h, doc.sc);
    let mut res = HandResult::default();
    res.flat = is_flat(&doc.data, w, hh);
    let h = &effective(h, res.flat);
    if h.bg_cut {
        cut_background_ex(&mut doc.data, w, hh, h.bg_tol, h.bg_inner);
    }
    let mut keep = vec![false; w * hh];
    for b in text_boxes {
        let (x0, y0) = (((b[0] * sc) as usize).saturating_sub(4), ((b[1] * sc) as usize).saturating_sub(4));
        let (x1, y1) = (((b[2] * sc) as usize + 4).min(w), ((b[3] * sc) as usize + 4).min(hh));
        for y in y0..y1 {
            for x in x0..x1 {
                keep[y * w + x] = true;
            }
        }
    }
    res.erase = vec![false; w * hh];
    if h.lines {
        let (lines, erase) = find_lines(&doc.data, w, hh, sc, &keep);
        res.erase = erase;
        res.lines = lines
            .into_iter()
            .map(|mut l| {
                for p in l.pts.iter_mut() {
                    *p = [p[0] / sc, p[1] / sc];
                }
                l.width /= sc;
                l
            })
            .collect();
    }
    doc.hand = res;
}

/// Stufe B: Text und Linien übermalen, Fotobereiche beruhigen, Farben, Pfade,
/// Text einsetzen, Verläufe. `k` = Farbanzahl (0 = automatisch, etwas reichlicher).
pub fn finish(doc: &mut Doc, o: &Opts, k: usize, h: &HandOpts, texts: &[TextOut]) {
    // Illustration (gezeichnete Figuren, Schattierung, Glanzlichter): Hunderte „feine Linien“
    // sind dort Zeichnung, keine Linien, und Schattierungen sind gewollt – also keine
    // Fotobereiche vereinfachen, sondern viele saubere Farbflächen wie beim Posterisieren
    let illu = match h.kind {
        1 => false,
        2 => true,
        _ => !doc.hand.flat && doc.hand.lines.len() >= 250,
    };
    doc.hand.illu = illu;
    let hi;
    let h = if illu {
        hi = HandOpts { lines: false, photo: false, gradients: false, ..h.clone() };
        &hi
    } else {
        h
    };
    let h = &effective(h, doc.hand.flat);
    let (w, hh, sc) = (doc.w, doc.h, doc.sc);
    let n = w * hh;
    let mut erase = std::mem::take(&mut doc.hand.erase);
    if erase.len() != n || illu {
        erase = vec![false; n];
    }
    if illu {
        doc.hand.lines.clear();
        // Kanten-KI: wo sind echte Kanten, wo nur Schattierung/Glanz?
        let ki = if std::env::var_os("ZMN_KI_AUS").is_some() { None } else { crate::ki::kanten(&doc.data, w, hh, 768) };
        // Rauschen und JPEG-Blöcke glätten, Kanten bleiben
        let roh = doc.data.clone();
        doc.data = vector::bilateral(&doc.data, w, hh, 3, 20.0);
        if let Some(e) = &ki {
            // wo sicher keine Kante ist, kräftig glätten: Schattierung wird zu ruhigen Flächen
            let weich = vector::bilateral(&roh, w, hh, 4, 45.0);
            for p in 0..n {
                if e[p] < 0.15 {
                    doc.data[p * 4..p * 4 + 3].copy_from_slice(&weich[p * 4..p * 4 + 3]);
                }
            }
        }
        // Kanten schärfen: Übergangspixel (Kantenglättung, Unschärfe) auf die nähere Seite
        // der Kante setzen – sonst entstehen zwischen zwei Farben schmale Säume in Mischfarben
        let tr = (sc.round() as usize).max(1);
        // drei Durchgänge mit kleinem Radius: Kanten werden steil, feine Details bleiben
        // (größerer Radius wäre schärfer, frisst aber Glanzlinien und Sterne)
        for _ in 0..3 {
            doc.data = toggle_sharpen(&doc.data, w, hh, tr, 24.0, ki.as_deref());
        }
        doc.hand.kanten = ki.unwrap_or_default();
        if std::env::var_os("ZMN_DEBUG").is_some() {
            eprintln!("    Bildart: Illustration");
        }
    }
    let k = if illu && k == 0 { 64 } else { k };
    let mut text_px = vec![false; n];
    for t in texts {
        for &p in &t.erase {
            if p < n {
                erase[p] = true;
                text_px[p] = true;
            }
        }
    }
    for p in 0..n {
        if doc.data[p * 4 + 3] < 128 {
            erase[p] = false;
        }
    }
    let before = doc.data.clone();
    inpaint(&mut doc.data, w, hh, &erase);
    if h.photo {
        let before_calm = doc.data.clone();
        // scharfe Kanten (Schrift, Linien) vor dem Vereinfachen merken – Lichter und
        // Fotoflächen sind weich und dürfen weg, Schrift muss bleiben
        let sharp = sharp_mask(&doc.data, w, hh, sc);
        // Fotobereiche vereinfachen – auch ohne Druckmodus, sonst entstehen Tarnflecken
        let (frac, mut busy) = calm_photo_ex(&mut doc.data, w, hh, sc, h.print_photo < 2);
        if busy.len() == n {
            for p in 0..n {
                if sharp[p] {
                    busy[p] = false;
                }
            }
            // geschützte Pixel bekommen ihre ursprüngliche Farbe zurück
            for p in 0..n {
                if sharp[p] {
                    doc.data[p * 4..p * 4 + 4].copy_from_slice(&before_calm[p * 4..p * 4 + 4]);
                }
            }
        }
        doc.hand.photo = frac;
        if std::env::var_os("ZMN_DEBUG").is_some() {
            eprintln!("    Fotobereiche: {:.0} % des Bildes", frac * 100.0);
        }
        if h.print_photo < 2 && busy.len() == n {
            simplify_photo(&mut doc.data, &busy, h.print_photo);
        }
        // feine Muster (Waben, Raster) auch in ruhigen Flächen glätten,
        // damit z. B. eine Goldfläche nicht in Farbstreifen zerfällt
        let r = ((3.0 * sc).round() as usize).clamp(2, 5);
        let f = vector::bilateral(&doc.data, w, hh, r, 30.0);
        doc.data = vector::bilateral(&f, w, hh, r, 30.0);
    }
    // Vorlage für Verläufe: geglättetes Bild, unter dem Text aber die echte Schriftfarbe
    let mut orig = doc.data.clone();
    for p in 0..n {
        if text_px[p] {
            orig[p * 4..p * 4 + 4].copy_from_slice(&before[p * 4..p * 4 + 4]);
        }
    }
    doc.hand.orig = orig;
    doc.q = vector::quantize(&doc.data, w, hh);
    set_colors(doc, k, h.gradients || h.print);
    doc.hand.saved = texts.to_vec();
    map_and_trace(doc, o, h);
}

/// Zuordnung, ggf. Druckaufbereitung, Pfade, dann Text und Verläufe.
fn map_and_trace(doc: &mut Doc, o: &Opts, h: &HandOpts) {
    let oi;
    // Illustration: Splitter in die Nachbarfläche legen („Flächen beruhigen“ 2)
    let o = if doc.hand.illu && o.calm < 2.0 {
        oi = Opts { calm: 2.0, ..o.clone() };
        &oi
    } else {
        o
    };
    doc.hand.print = h.print;
    if h.print {
        // Farben von Schrift und Linien müssen erhalten bleiben (z. B. weiße Schrift,
        // auch wenn Weiß sonst kaum vorkommt)
        let mut need: Vec<[u8; 3]> = doc.hand.saved.iter().filter(|t| !t.shapes.is_empty()).map(|t| t.color).collect();
        // Linienfarben bündeln (ähnliche Töne zählen als eine Farbe)
        for l in &doc.hand.lines {
            let cf = l.color.map(|v| v as f64);
            let lu = 0.299 * cf[0] + 0.587 * cf[1] + 0.114 * cf[2];
            let len: f64 = l.pts.windows(2).map(|q| (q[1][0] - q[0][0]).hypot(q[1][1] - q[0][1])).sum();
            if !(lu > 200.0 || lu < 45.0) || len < doc.src_w as f64 * 0.08 {
                continue;
            }
            if !need.iter().any(|c| cdist(c.map(|v| v as f64), cf) < 45.0) {
                need.push(l.color);
            }
        }
        let mut keep: Vec<usize> = Vec::new();
        for c in need {
            let gi = nearest_group_ex(doc, c, true);
            if !keep.contains(&gi) {
                keep.push(gi);
            }
        }
        if std::env::var_os("ZMN_DEBUG").is_some() {
            eprintln!("    Farben vorher: {:?}, Pflicht {:?}", (0..doc.groups.len()).map(|i| vector::hex(doc.gcol(i))).collect::<Vec<_>>(), keep);
        }
        if h.print_palette.is_empty() {
            merge_shades(doc, &mut keep);
            limit_colors(doc, h.print_colors, &keep);
        } else {
            map_palette(doc, &h.print_palette);
        }
        if std::env::var_os("ZMN_DEBUG").is_some() {
            eprintln!("    Farben nachher: {:?}", (0..doc.groups.len()).map(|i| vector::hex(doc.gcol(i))).collect::<Vec<_>>());
        }
    }
    doc.apply_map(o);
    doc.hand.simplify = h.simplify;
    if doc.hand.illu && h.simplify > 0 && doc.hand.kanten.len() == doc.w * doc.h {
        merge_weak(doc);
    }
    if h.print {
        print_fix(doc, h);
        if h.print_round_mm > 0.0 {
            let ppm = doc.w as f64 / h.print_width_mm.max(1.0);
            round_corners(doc, (h.print_round_mm * ppm) as f32);
        }
    }
    if h.print && h.print_round_mm > 0.0 {
        // gerundete Druckecken nicht wieder schärfen
        let mut oc = o.clone();
        oc.sharpen = false;
        doc.vectorize(&oc);
    } else {
        doc.vectorize(o);
    }
    if h.print {
        doc.hand.texts = doc.hand.saved.iter().filter(|t| !t.shapes.is_empty()).count();
        doc.hand.grads.clear();
    } else {
        add_texts_and_gradients(doc, h);
    }
}

/// Farbanzahl auf höchstens n begrenzen: ähnlichste Gruppen zusammenlegen
/// (kleine Gruppen zuerst, gewichtet nach Fläche).
fn limit_colors(doc: &mut Doc, n: usize, keep: &[usize]) {
    let n = n.max(1);
    let mut keep: Vec<usize> = keep.to_vec();
    loop {
        let live: Vec<usize> = (0..doc.groups.len()).filter(|&i| !doc.groups[i].transp).collect();
        if live.len() <= n {
            break;
        }
        let mut best: Option<(f64, usize, usize)> = None;
        for (ia, &a) in live.iter().enumerate() {
            for &b in &live[ia + 1..] {
                let (ca, cb) = (doc.gcol(a).map(|v| v as f64), doc.gcol(b).map(|v| v as f64));
                let wsmall = doc.group_weight(&doc.groups[a]).min(doc.group_weight(&doc.groups[b])) as f64;
                // dunkle Töne wirken im Druck fast gleich: Abstand zwischen zwei dunklen Farben halbieren
                let la = 0.299 * ca[0] + 0.587 * ca[1] + 0.114 * ca[2];
                let lb = 0.299 * cb[0] + 0.587 * cb[1] + 0.114 * cb[2];
                let dark = if la < 85.0 && lb < 85.0 { 0.5 } else { 1.0 };
                let cdist = |x: [f64; 3], y: [f64; 3]| cdist(x, y) * dark;
                // Pflichtfarben (Schrift, Linien) nur notfalls zusammenlegen – dann
                // nach reinem Farbabstand, damit z. B. Weiß nicht wegen kleiner Fläche verschwindet
                let nk = keep.contains(&a) as u8 + keep.contains(&b) as u8;
                let cost = match nk {
                    0 => cdist(ca, cb) * (wsmall + 1.0).powf(0.15),
                    1 => cdist(ca, cb) * (wsmall + 1.0).powf(0.15),
                    _ => 1e15 + cdist(ca, cb),
                };
                if best.map(|x| cost < x.0).unwrap_or(true) {
                    best = Some((cost, a, b));
                }
            }
        }
        let Some((_, mut a, mut b)) = best else { break };
        // die Pflichtfarbe bleibt Ziel, damit ihr Farbton erhalten bleibt
        if keep.contains(&b) && !keep.contains(&a) {
            std::mem::swap(&mut a, &mut b);
        }
        // Pflichtfarbe behält ihren eigenen Farbton
        if keep.contains(&a) && doc.groups[a].over.is_none() {
            doc.groups[a].over = Some(doc.gcol(a));
        }
        let src = std::mem::take(&mut doc.groups[b].src);
        doc.groups[a].src.extend(src);
        doc.groups.remove(b);
        keep = keep.into_iter().filter(|&x| x != b).map(|x| if x > b { x - 1 } else { x }).collect();
    }
    doc.k = doc.groups.len();
}

fn hsv(c: [u8; 3]) -> (f64, f64, f64) {
    let (r, g, b) = (c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0);
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let d = mx - mn;
    let h = if d < 1e-9 {
        0.0
    } else if mx == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if mx == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (if h < 0.0 { h + 360.0 } else { h }, if mx > 0.0 { d / mx } else { 0.0 }, mx)
}

/// Schattierungen derselben Farbe (gleicher Farbton, kräftig, nur heller/dunkler)
/// zur flächengrößeren Gruppe legen – Gold mit Schatten bleibt ein Gold.
fn merge_shades(doc: &mut Doc, keep: &mut Vec<usize>) {
    loop {
        let n = doc.groups.len();
        let mut best: Option<(f64, usize, usize)> = None;
        for a in 0..n {
            for b in a + 1..n {
                if doc.groups[a].transp || doc.groups[b].transp {
                    continue;
                }
                let (ha, sa, va) = hsv(doc.gcol(a));
                let (hb, sb, vb) = hsv(doc.gcol(b));
                let dh = (ha - hb).abs().min(360.0 - (ha - hb).abs());
                if sa > 0.45 && sb > 0.45 && dh < 12.0 && va.min(vb) > 0.35 && (va - vb).abs() < 0.35 {
                    let d = dh + (va - vb).abs() * 40.0;
                    if best.map(|x| d < x.0).unwrap_or(true) {
                        best = Some((d, a, b));
                    }
                }
            }
        }
        let Some((_, a, b)) = best else { break };
        let (big, small) = if doc.group_weight(&doc.groups[a]) >= doc.group_weight(&doc.groups[b]) { (a, b) } else { (b, a) };
        if doc.groups[big].over.is_none() {
            doc.groups[big].over = Some(doc.gcol(big));
        }
        let src = std::mem::take(&mut doc.groups[small].src);
        doc.groups[big].src.extend(src);
        doc.groups.remove(small);
        let was_kept = keep.contains(&small);
        *keep = keep.iter().filter(|&&x| x != small).map(|&x| if x > small { x - 1 } else { x }).collect();
        let nb = if big > small { big - 1 } else { big };
        if was_kept && !keep.contains(&nb) {
            keep.push(nb);
        }
    }
    doc.k = doc.groups.len();
}

/// Jede Farbgruppe der nächsten vorgegebenen Filamentfarbe zuordnen; gleiche
/// Filamente werden zu einer Gruppe.
fn map_palette(doc: &mut Doc, pal: &[[u8; 3]]) {
    let mut merged: Vec<vector::Group> = Vec::new();
    let mut slot_of: Vec<Option<usize>> = vec![None; pal.len()];
    for gi in 0..doc.groups.len() {
        if doc.groups[gi].transp {
            merged.push(doc.groups[gi].clone());
            continue;
        }
        let c = doc.gcol(gi).map(|v| v as f64);
        let pi = (0..pal.len()).min_by(|&a, &b| cdist(c, pal[a].map(|v| v as f64)).partial_cmp(&cdist(c, pal[b].map(|v| v as f64))).unwrap()).unwrap_or(0);
        match slot_of[pi] {
            Some(m) => {
                let src = doc.groups[gi].src.clone();
                merged[m].src.extend(src);
            }
            None => {
                slot_of[pi] = Some(merged.len());
                merged.push(vector::Group { src: doc.groups[gi].src.clone(), over: Some(pal[pi]), transp: false, fixed: false });
            }
        }
    }
    doc.groups = merged;
    doc.k = doc.groups.len();
}

/// Abstand zum nächsten Pixel außerhalb der Maske (Fasen-Abstand 3/4, in Pixeln).
pub(crate) fn dist_in(m: &[bool], w: usize, h: usize) -> Vec<f32> {
    let big = 1e9f32;
    let mut d: Vec<f32> = m.iter().map(|&b| if b { big } else { 0.0 }).collect();
    for y in 0..h {
        for x in 0..w {
            let p = y * w + x;
            if d[p] == 0.0 {
                continue;
            }
            let mut v = d[p];
            if x == 0 || y == 0 {
                v = v.min(1.0);
            }
            if x > 0 {
                v = v.min(d[p - 1] + 1.0);
            }
            if y > 0 {
                v = v.min(d[p - w] + 1.0);
                if x > 0 {
                    v = v.min(d[p - w - 1] + 1.4142);
                }
                if x + 1 < w {
                    v = v.min(d[p - w + 1] + 1.4142);
                }
            }
            d[p] = v;
        }
    }
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let p = y * w + x;
            if d[p] == 0.0 {
                continue;
            }
            let mut v = d[p];
            if x + 1 == w || y + 1 == h {
                v = v.min(1.0);
            }
            if x + 1 < w {
                v = v.min(d[p + 1] + 1.0);
            }
            if y + 1 < h {
                v = v.min(d[p + w] + 1.0);
                if x + 1 < w {
                    v = v.min(d[p + w + 1] + 1.4142);
                }
                if x > 0 {
                    v = v.min(d[p + w - 1] + 1.4142);
                }
            }
            d[p] = v;
        }
    }
    d
}

/// Öffnen mit rundem Werkzeug: entfernt alles schmaler als 2r und rundet Spitzen.
fn open_round(m: &[bool], w: usize, h: usize, r: f32) -> Vec<bool> {
    let d = dist_in(m, w, h);
    let core: Vec<bool> = d.iter().map(|&v| v > r).collect();
    let inv: Vec<bool> = core.iter().map(|&b| !b).collect();
    let dc = dist_in(&inv, w, h);
    (0..w * h).map(|p| m[p] && (core[p] || dc[p] <= r + 0.5)).collect()
}

fn dilate_round(m: &[bool], w: usize, h: usize, r: f32) -> Vec<bool> {
    let inv: Vec<bool> = m.iter().map(|&b| !b).collect();
    let d = dist_in(&inv, w, h);
    (0..w * h).map(|p| m[p] || d[p] <= r).collect()
}

/// Spitze Ecken abrunden und Kanten beruhigen: jede Farbe als weiche Maske
/// (Kastenfilter, dreimal ≈ Gauß mit Radius r), jedes Pixel bekommt die Farbe mit
/// dem höchsten Anteil. Spitzen werden zu Bögen mit etwa Radius r, innen wie außen;
/// Flächen und Striche breiter als ~2r bleiben unverändert.
fn round_corners(doc: &mut Doc, r: f32) {
    let (w, h) = (doc.w, doc.h);
    let n = w * h;
    if r < 1.0 || doc.g.len() != n {
        return;
    }
    let br = ((r * 0.75).round() as usize).max(1);
    let labels: Vec<i16> = {
        let mut v: Vec<i16> = doc.g.clone();
        v.sort();
        v.dedup();
        v
    };
    if labels.len() < 2 {
        return;
    }
    let blur = |m: &mut Vec<f32>| {
        let mut t = vec![0f32; n];
        for _ in 0..3 {
            for y in 0..h {
                let row = &m[y * w..(y + 1) * w];
                let mut acc = 0f32;
                let mut cnt = 0f32;
                for x in 0..br.min(w) {
                    acc += row[x];
                    cnt += 1.0;
                }
                for x in 0..w {
                    if x + br < w {
                        acc += row[x + br];
                        cnt += 1.0;
                    }
                    if x > br {
                        acc -= row[x - br - 1];
                        cnt -= 1.0;
                    }
                    t[y * w + x] = acc / cnt;
                }
            }
            for x in 0..w {
                let mut acc = 0f32;
                let mut cnt = 0f32;
                for y in 0..br.min(h) {
                    acc += t[y * w + x];
                    cnt += 1.0;
                }
                for y in 0..h {
                    if y + br < h {
                        acc += t[(y + br) * w + x];
                        cnt += 1.0;
                    }
                    if y > br {
                        acc -= t[(y - br - 1) * w + x];
                        cnt -= 1.0;
                    }
                    m[y * w + x] = acc / cnt;
                }
            }
        }
    };
    let mut best = vec![0f32; n];
    let mut out = doc.g.clone();
    for &l in &labels {
        let mut m: Vec<f32> = doc.g.iter().map(|&g| if g == l { 1.0 } else { 0.0 }).collect();
        blur(&mut m);
        for p in 0..n {
            // bei Gleichstand bleibt die bisherige Farbe
            if m[p] > best[p] + 1e-4 || (doc.g[p] == l && m[p] >= best[p] - 1e-4) {
                best[p] = m[p];
                out[p] = l;
            }
        }
    }
    if std::env::var_os("ZMN_DEBUG").is_some() {
        let c = |g: &[i16]| labels.iter().map(|&l| g.iter().filter(|&&x| x == l).count()).collect::<Vec<_>>();
        eprintln!("    Ecken abrunden (r {:.1} px): {:?} → {:?}", r, c(&doc.g), c(&out));
    }
    doc.g = out;
}


/// Kantenschärfung nach Kramer-Bruckner: in Kantenbereichen (großer Helligkeitsunterschied
/// im Umfeld) bekommt jedes Pixel die Farbe des hellsten oder dunkelsten Nachbarn – je
/// nachdem, welchem es näher ist. Glatte Verläufe bleiben unverändert.
/// `kanten`: Kantenkarte der KI – nur dort schärfen, wo eine echte Kante sein kann.
fn toggle_sharpen(d: &[u8], w: usize, h: usize, r: usize, thresh: f64, kanten: Option<&[f32]>) -> Vec<u8> {
    let mut out = d.to_vec();
    let lumv: Vec<f64> = (0..w * h).map(|p| lum(d, p)).collect();
    for y in 0..h {
        for x in 0..w {
            let p = y * w + x;
            if d[p * 4 + 3] < 128 || kanten.is_some_and(|k| k[p] < 0.3) {
                continue;
            }
            let (mut lo, mut hi) = (p, p);
            for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                    let q = yy * w + xx;
                    if d[q * 4 + 3] < 128 {
                        continue;
                    }
                    if lumv[q] < lumv[lo] {
                        lo = q;
                    }
                    if lumv[q] > lumv[hi] {
                        hi = q;
                    }
                }
            }
            if lumv[hi] - lumv[lo] < thresh {
                continue;
            }
            // nach Farbabstand entscheiden (nicht nur Helligkeit): rot/schwarz/gold sauber trennen
            let c = px(d, p);
            let (a, b) = (px(d, lo), px(d, hi));
            let q = if cdist(c, a) <= cdist(c, b) { lo } else { hi };
            out[p * 4..p * 4 + 3].copy_from_slice(&d[q * 4..q * 4 + 3]);
        }
    }
    out
}


/// Flächen zusammenlegen, deren gemeinsame Grenze laut Kanten-KI keine echte Kante ist
/// (Schattierungsstufen, Glanzränder) – so entstehen wenige ruhige Flächen mit harten
/// Kanten statt vieler Stufen. Ähnliche Farben vorausgesetzt; die größere Fläche gewinnt.
fn merge_weak(doc: &mut Doc) {
    let (w, h) = (doc.w, doc.h);
    let n = w * h;
    let e = &doc.hand.kanten;
    // zusammenhängende Flächen
    let mut comp = vec![u32::MAX; n];
    let mut cgrp: Vec<i16> = Vec::new();
    let mut csize: Vec<usize> = Vec::new();
    let mut st = Vec::new();
    for s0 in 0..n {
        if comp[s0] != u32::MAX || doc.g[s0] < 0 {
            continue;
        }
        let id = cgrp.len() as u32;
        let g = doc.g[s0];
        cgrp.push(g);
        let mut cnt = 0;
        comp[s0] = id;
        st.push(s0);
        while let Some(p) = st.pop() {
            cnt += 1;
            let (x, y) = (p % w, p / w);
            for q in [if x > 0 { Some(p - 1) } else { None }, if x + 1 < w { Some(p + 1) } else { None }, if y > 0 { Some(p - w) } else { None }, if y + 1 < h { Some(p + w) } else { None }].into_iter().flatten() {
                if comp[q] == u32::MAX && doc.g[q] == g {
                    comp[q] = id;
                    st.push(q);
                }
            }
        }
        csize.push(cnt);
    }
    // Grenzen: Summe der Kantenwahrscheinlichkeit je Flächenpaar
    let mut grenz: std::collections::HashMap<(u32, u32), (f32, u32)> = std::collections::HashMap::new();
    for y in 0..h {
        for x in 0..w {
            let p = y * w + x;
            let a = comp[p];
            if a == u32::MAX {
                continue;
            }
            for q in [if x + 1 < w { Some(p + 1) } else { None }, if y + 1 < h { Some(p + w) } else { None }].into_iter().flatten() {
                let b = comp[q];
                if b == u32::MAX || b == a {
                    continue;
                }
                let key = if a < b { (a, b) } else { (b, a) };
                let v = grenz.entry(key).or_insert((0.0, 0));
                v.0 += e[p].max(e[q]);
                v.1 += 1;
            }
        }
    }
    let cols: Vec<[f64; 3]> = (0..doc.groups.len()).map(|i| doc.gcol(i).map(|v| v as f64)).collect();
    // Grenze gilt als „keine echte Kante“ unter kt, Farben dürfen höchstens kd auseinander liegen
    let (kt, kd): (f32, f64) = match doc.hand.simplify {
        2 => (0.12, 60.0),
        _ => (0.08, 45.0),
    };
    let mut paare: Vec<(f32, u32, u32)> = grenz
        .into_iter()
        .filter(|(_, (s, c))| *c >= 3 && *s / (*c as f32) < kt)
        .map(|((a, b), (s, c))| (s / c as f32, a, b))
        .filter(|&(_, a, b)| cdist(cols[cgrp[a as usize] as usize], cols[cgrp[b as usize] as usize]) < kd)
        .collect();
    // schwächste Grenzen zuerst
    paare.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut par: Vec<u32> = (0..cgrp.len() as u32).collect();
    fn find(par: &mut [u32], mut x: u32) -> u32 {
        while par[x as usize] != x {
            par[x as usize] = par[par[x as usize] as usize];
            x = par[x as usize];
        }
        x
    }
    let mut merged = 0usize;
    for (_, a, b) in paare {
        let (ra, rb) = (find(&mut par, a), find(&mut par, b));
        if ra == rb {
            continue;
        }
        let (big, small) = if csize[ra as usize] >= csize[rb as usize] { (ra, rb) } else { (rb, ra) };
        par[small as usize] = big;
        csize[big as usize] += csize[small as usize];
        merged += 1;
    }
    if merged == 0 {
        return;
    }
    for p in 0..n {
        let c = comp[p];
        if c != u32::MAX {
            let r = find(&mut par, c);
            doc.g[p] = cgrp[r as usize];
        }
    }
    if std::env::var_os("ZMN_DEBUG").is_some() {
        eprintln!("    Kanten-KI: {merged} schwache Grenzen aufgelöst");
    }
}


/// Aufbereitung für den 3D-Druck: Linien und Text als Flächen mit
/// Mindeststärke einbrennen, dann jede Farbe rund öffnen – schmale Streifen,
/// Splitter und Spitzen verschwinden, die Lücken füllt die Nachbarfarbe.
fn print_fix(doc: &mut Doc, h: &HandOpts) {
    let (w, hh, sc) = (doc.w, doc.h, doc.sc);
    let n = w * hh;
    if doc.g.len() != n || n == 0 {
        return;
    }
    // Analysepixel je mm
    let ppm = w as f64 / h.print_width_mm.max(1.0);
    let rmin = (h.print_min_mm * ppm / 2.0).max(0.6) as f32;
    // Linien einbrennen (mindestens so breit wie erlaubt)
    let lines = std::mem::take(&mut doc.hand.lines);
    // eingebrannte Linien und Schrift haben Vorrang vor dem Verbreitern anderer Flächen
    let mut protect = vec![false; n];
    if std::env::var_os("ZMN_DEBUG").is_some() {
        eprintln!("    Druck: {} Linien einbrennen, rmin {:.1} px", lines.len(), rmin);
    }
    for ln in &lines {
        let pts: Vec<Pt> = ln.pts.iter().map(|q| [q[0] * sc, q[1] * sc]).collect();
        let mut cov = vec![0f32; n];
        stroke_line(&mut cov, w, hh, &pts, ln.closed, (ln.width * sc).max(2.0 * rmin as f64 + 1.0), 1);
        // Untergrund der Linie (häufigste Farbe im Saum) – die Linie darf nicht
        // dieselbe Farbe bekommen, sonst verschwindet sie
        let mut ring = vec![0f32; n];
        stroke_line(&mut ring, w, hh, &pts, ln.closed, (ln.width * sc).max(2.0 * rmin as f64 + 1.0) + 6.0, 1);
        let mut under: std::collections::HashMap<i16, usize> = std::collections::HashMap::new();
        for p in 0..n {
            if ring[p] >= 0.5 && cov[p] < 0.5 {
                *under.entry(doc.g[p]).or_insert(0) += 1;
            }
        }
        let bg = under.into_iter().max_by_key(|x| x.1).map(|x| x.0).unwrap_or(-1);
        let mut gi = nearest_group_ex(doc, ln.color, false) as i16;
        if gi == bg {
            // zweitnächste Farbe nehmen
            let cf = ln.color.map(|v| v as f64);
            let mut best = (f64::MAX, gi);
            for g in 0..doc.groups.len() {
                if g as i16 == bg || doc.groups[g].transp {
                    continue;
                }
                let dd = cdist(cf, doc.gcol(g).map(|v| v as f64));
                if dd < best.0 {
                    best = (dd, g as i16);
                }
            }
            gi = best.1;
        }
        if std::env::var_os("ZMN_DEBUG").is_some() {
            eprintln!("      Linie {} -> Gruppe {} {} bei {:?} breite {:.1}", vector::hex(ln.color), gi, vector::hex(doc.gcol(gi as usize)), ln.pts.first().map(|p| (p[0].round(), p[1].round())), ln.width);
        }
        for p in 0..n {
            if cov[p] >= 0.5 && doc.g[p] >= 0 {
                doc.g[p] = gi;
                protect[p] = true;
            }
        }
    }
    // Text einbrennen, dünne Striche verstärken
    let saved = doc.hand.saved.clone();
    for t in &saved {
        if t.shapes.is_empty() {
            continue;
        }
        let polys: Vec<Vec<Pt>> = t.shapes.iter().flat_map(|sp| flatten(sp, 0.4)).map(|p| p.into_iter().map(|q| [q[0] * sc, q[1] * sc]).collect()).collect();
        let mut cov = vec![0f32; n];
        fill_evenodd(&mut cov, w, hh, &polys, 2);
        let mask: Vec<bool> = cov.iter().map(|&v| v >= 0.5).collect();
        // dünne Schrift so weit verstärken, dass sie die Mindestbreite hält
        let mut m2 = mask.clone();
        let mut grow = 0.0f32;
        while grow < rmin + 1.0 {
            let total = m2.iter().filter(|&&b| b).count().max(1);
            let kept = open_round(&m2, w, hh, rmin).iter().filter(|&&b| b).count();
            if kept as f64 >= 0.92 * total as f64 {
                break;
            }
            grow += 0.5;
            m2 = dilate_round(&mask, w, hh, grow);
        }
        let gi = nearest_group_ex(doc, t.color, false) as i16;
        for p in 0..n {
            if m2[p] && doc.g[p] >= 0 {
                doc.g[p] = gi;
                protect[p] = true;
            }
        }
    }
    let dbg = std::env::var_os("ZMN_DEBUG").is_some();
    let count = |g: &[i16]| { let mut c = std::collections::BTreeMap::new(); for &v in g { *c.entry(v).or_insert(0usize) += 1; } c };
    if dbg { eprintln!("    nach Einbrennen: {:?}", count(&doc.g)); }
    // jede Farbe (auch transparent) rund öffnen
    for _pass in 0..2 {
        let mut labels: Vec<i16> = doc.g.clone();
        labels.sort();
        labels.dedup();
        let mut orphan = vec![false; n];
        // lange, schmale Teile (Linien, dünne Schrift, Rahmen) werden verbreitert
        // statt entfernt; kurze Splitter und Spitzen gehen an die Nachbarfarbe
        let mut thicken: Vec<(Vec<usize>, i16, f32)> = Vec::new();
        for &lab in &labels {
            let m: Vec<bool> = doc.g.iter().map(|&v| v == lab).collect();
            let keep = open_round(&m, w, hh, rmin);
            // eingebrannte Schrift und Linien werden nie entfernt
            let rem: Vec<bool> = (0..n).map(|p| m[p] && !keep[p] && !protect[p]).collect();
            if !rem.iter().any(|&b| b) {
                continue;
            }
            let din = dist_in(&m, w, hh);
            let mut seen = vec![false; n];
            for st in 0..n {
                if !rem[st] || seen[st] {
                    continue;
                }
                let mut comp = vec![st];
                seen[st] = true;
                let mut i = 0;
                while i < comp.len() {
                    let p = comp[i];
                    i += 1;
                    let (x, y) = (p % w, p / w);
                    for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)] {
                        let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                        if xx < 0 || yy < 0 || xx >= w as i64 || yy >= hh as i64 {
                            continue;
                        }
                        let q = yy as usize * w + xx as usize;
                        if rem[q] && !seen[q] {
                            seen[q] = true;
                            comp.push(q);
                        }
                    }
                }
                let half = comp.iter().map(|&p| din[p]).fold(0.0f32, f32::max).max(0.5);
                let len = comp.len() as f32 / (2.0 * half);
                // hängt das schmale Stück an einem dicken Teil derselben Farbe (z. B. dünner
                // Bogen eines Buchstabens), gehört es zur Form und wird verbreitert
                let attached = comp.iter().any(|&p| {
                    let (x, y) = (p % w, p / w);
                    [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)].iter().any(|(dx, dy)| {
                        let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                        xx >= 0 && yy >= 0 && xx < w as i64 && yy < hh as i64 && keep[yy as usize * w + xx as usize]
                    })
                });
                // durchsichtige Teile werden nie verbreitert (nur Löcher füllen)
                if lab >= 0 && (len >= 2.5 * rmin || (attached && len >= 1.2 * rmin)) {
                    thicken.push((comp.clone(), lab, (rmin - half + 2.0).max(0.0)));
                }
                for p in comp {
                    orphan[p] = true;
                }
            }
        }
        if !orphan.iter().any(|&b| b) {
            break;
        }
        // Waisen von außen nach innen mit der häufigsten Nachbarfarbe füllen
        let mut guard = 0;
        while orphan.iter().any(|&b| b) && guard < 200 {
            guard += 1;
            let mut fill = Vec::new();
            for y in 0..hh {
                for x in 0..w {
                    let p = y * w + x;
                    if !orphan[p] {
                        continue;
                    }
                    let mut cnt: Vec<(i16, u8)> = Vec::new();
                    for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)] {
                        let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                        if xx < 0 || yy < 0 || xx >= w as i64 || yy >= hh as i64 {
                            continue;
                        }
                        let q = yy as usize * w + xx as usize;
                        if orphan[q] {
                            continue;
                        }
                        match cnt.iter_mut().find(|c| c.0 == doc.g[q]) {
                            Some(c) => c.1 += 1,
                            None => cnt.push((doc.g[q], 1)),
                        }
                    }
                    if let Some(&(v, _)) = cnt.iter().max_by_key(|c| c.1) {
                        fill.push((p, v));
                    }
                }
            }
            if fill.is_empty() {
                break;
            }
            for (p, v) in fill {
                doc.g[p] = v;
                orphan[p] = false;
            }
        }
        if dbg { eprintln!("    nach Öffnen: {:?}, {} verbreitert", count(&doc.g), thicken.len()); }
        // verbreiterte Teile wieder einsetzen
        for (comp, lab, grow) in thicken {
            let mut m = vec![false; n];
            for p in comp {
                m[p] = true;
            }
            let m = dilate_round(&m, w, hh, grow);
            for p in 0..n {
                if m[p] && doc.g[p] >= 0 && (!protect[p] || doc.g[p] == lab) {
                    doc.g[p] = lab;
                }
            }
        }
    }
    // kleine Krümel (Inseln unter der Mindestfläche) mit der umgebenden Farbe füllen
    {
        let amin = (3.2 * rmin * rmin).max(6.0) as usize;
        let mut seen = vec![false; n];
        for st in 0..n {
            if seen[st] {
                continue;
            }
            let lab = doc.g[st];
            let mut comp = vec![st];
            seen[st] = true;
            let mut i = 0;
            while i < comp.len() && comp.len() <= amin {
                let p = comp[i];
                i += 1;
                let (x, y) = (p % w, p / w);
                for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
                    let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                    if xx < 0 || yy < 0 || xx >= w as i64 || yy >= hh as i64 {
                        continue;
                    }
                    let q = yy as usize * w + xx as usize;
                    if !seen[q] && doc.g[q] == lab {
                        seen[q] = true;
                        comp.push(q);
                    }
                }
            }
            if comp.len() > amin || comp.iter().any(|&p| protect[p]) {
                // große Fläche: restliche Pixel als gesehen markieren, damit sie nicht neu starten
                let mut stack: Vec<usize> = comp[i..].to_vec();
                while let Some(p) = stack.pop() {
                    let (x, y) = (p % w, p / w);
                    for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
                        let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                        if xx < 0 || yy < 0 || xx >= w as i64 || yy >= hh as i64 {
                            continue;
                        }
                        let q = yy as usize * w + xx as usize;
                        if !seen[q] && doc.g[q] == lab {
                            seen[q] = true;
                            stack.push(q);
                        }
                    }
                }
                continue;
            }
            // häufigste Nachbarfarbe
            let mut cnt: std::collections::HashMap<i16, usize> = std::collections::HashMap::new();
            let inside: std::collections::HashSet<usize> = comp.iter().copied().collect();
            for &p in &comp {
                let (x, y) = (p % w, p / w);
                for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
                    let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                    if xx < 0 || yy < 0 || xx >= w as i64 || yy >= hh as i64 {
                        continue;
                    }
                    let q = yy as usize * w + xx as usize;
                    if !inside.contains(&q) {
                        *cnt.entry(doc.g[q]).or_insert(0) += 1;
                    }
                }
            }
            if let Some((&v, _)) = cnt.iter().max_by_key(|x| *x.1) {
                for &p in &comp {
                    doc.g[p] = v;
                }
            }
        }
    }
    doc.hand.lines.clear();
    if let Some(dir) = std::env::var_os("ZMN_DEBUG_DIR") {
        let mut pgm = format!("P5 {w} {hh} 255\n").into_bytes();
        pgm.extend(doc.g.iter().map(|&v| if v < 0 { 0u8 } else { 60 + (v as u8).wrapping_mul(60) }));
        let _ = std::fs::write(std::path::Path::new(&dir).join("druck-g.pgm"), pgm);
    }
}

/// Farbanzahl einer flachen Grafik: alle deutlich verschiedenen Farben, die nicht
/// nur als Kantenglättung vorkommen (auch kleine wie ein roter Streifen).
fn flat_colors(doc: &Doc) -> Vec<[f64; 3]> {
    let tot: usize = doc.q.cnt.iter().sum::<usize>().max(1);
    let mut idx: Vec<usize> = (0..doc.q.pal.len()).collect();
    idx.sort_by(|a, b| doc.q.cnt[*b].cmp(&doc.q.cnt[*a]));
    let mut reps: Vec<[f64; 3]> = Vec::new();
    for i in idx {
        if (doc.q.cnt[i] as f64) < 0.0004 * tot as f64 {
            continue;
        }
        let c = doc.q.pal[i].map(|v| v as f64);
        if reps.iter().any(|r| cdist(*r, c) < 38.0) {
            continue;
        }
        // Mischfarbe zweier vorhandener Farben (Kantenglättung)? dann weglassen
        let mixed = reps.iter().enumerate().any(|(a, ra)| {
            reps[a + 1..].iter().any(|rb| {
                (1..10).any(|t| {
                    let f = t as f64 / 10.0;
                    cdist([0, 1, 2].map(|j| ra[j] * (1.0 - f) + rb[j] * f), c) < 14.0
                })
            })
        });
        if mixed && (doc.q.cnt[i] as f64) < 0.02 * tot as f64 {
            continue;
        }
        reps.push(c);
    }
    if std::env::var_os("ZMN_DEBUG").is_some() {
        eprintln!("    flache Grafik: {} Farben {:?}", reps.len(), reps.iter().map(|c| vector::hex(c.map(|v| v as u8))).collect::<Vec<_>>());
    }
    reps
}

/// Gruppen direkt aus den Grundfarben bilden: jeder Ton zur nächsten Grundfarbe.
fn groups_from(doc: &mut Doc, reps: &[[f64; 3]]) {
    let mut groups: Vec<vector::Group> = reps.iter().map(|r| vector::Group { src: Vec::new(), over: Some(r.map(|v| v.round() as u8)), transp: false, fixed: false }).collect();
    for (i, c) in doc.q.pal.iter().enumerate() {
        let c = c.map(|v| v as f64);
        let mut gi = (0..reps.len()).min_by(|&a, &b| cdist(c, reps[a]).partial_cmp(&cdist(c, reps[b])).unwrap()).unwrap();
        // Mischton der Kantenglättung zwischen zwei Grundfarben: zur näheren der beiden
        // (sonst landet z. B. Dunkelgold zwischen Gold und Schwarz bei Rot)
        if cdist(c, reps[gi]) > 10.0 {
            let mut best: Option<(f64, usize)> = None;
            for a in 0..reps.len() {
                for b in a + 1..reps.len() {
                    for t in 0..=20 {
                        let f = t as f64 / 20.0;
                        let m = [0, 1, 2].map(|j| reps[a][j] * (1.0 - f) + reps[b][j] * f);
                        let d = cdist(m, c);
                        if best.map(|x| d < x.0).unwrap_or(true) {
                            best = Some((d, if f < 0.5 { a } else { b }));
                        }
                    }
                }
            }
            if let Some((d, g)) = best {
                if d < cdist(c, reps[gi]) * 0.7 {
                    gi = g;
                }
            }
        }
        groups[gi].src.push(i);
    }
    groups.retain(|g| !g.src.is_empty());
    doc.groups = groups;
    doc.k = doc.groups.len();
}

/// Farbanzahl setzen (0 = automatisch, für Logos etwas reichlicher).
fn set_colors(doc: &mut Doc, k: usize, merge: bool) {
    if k == 0 && doc.hand.flat {
        let reps = flat_colors(doc);
        if !reps.is_empty() {
            groups_from(doc, &reps);
            doc.hand.k = doc.k;
            return;
        }
    }
    let kk = if k != 0 { k } else { (doc.q.auto + 4).min(doc.q.pal.len()).max(1) };
    doc.set_preset(kk);
    // mit Verläufen: nahe Schattierungen derselben Farbe zusammenlegen – der
    // Verlauf zeichnet die Schattierung dann weich nach statt in Streifen
    if merge && k == 0 {
        loop {
            let cols: Vec<[f64; 3]> = (0..doc.groups.len()).map(|i| doc.gcol(i).map(|v| v as f64)).collect();
            let mut best: Option<(f64, usize, usize)> = None;
            for a in 0..cols.len() {
                for b in a + 1..cols.len() {
                    let dd = cdist(cols[a], cols[b]);
                    if dd < 36.0 && best.map(|x| dd < x.0).unwrap_or(true) {
                        best = Some((dd, a, b));
                    }
                }
            }
            let Some((_, a, b)) = best else { break };
            let src = std::mem::take(&mut doc.groups[b].src);
            doc.groups[a].src.extend(src);
            doc.groups.remove(b);
        }
        doc.k = doc.groups.len();
    }
    doc.hand.k = doc.k;
}

fn add_texts_and_gradients(doc: &mut Doc, h: &HandOpts) {
    let texts = doc.hand.saved.clone();
    let mut ntext = 0;
    for t in &texts {
        if t.shapes.is_empty() {
            continue;
        }
        let gi = nearest_group(doc, t.color);
        doc.layers.push(Layer { idx: gi, subs: t.shapes.clone() });
        ntext += 1;
    }
    doc.hand.texts = ntext;
    doc.hand.grads.clear();
    if h.gradients {
        find_gradients(doc);
    }
}

/// Nach einer Änderung in der Oberfläche neu berechnen (Stufe wie bei
/// [`Doc::run`]: 0 = alles, 1 = Farben, 2 = Zuordnung, 3 = Pfade).
/// Texterkennung und Schriftwahl werden wiederverwendet.
pub fn refresh(doc: &mut Doc, o: &Opts, h: &HandOpts, k: usize, stage: u8) {
    let h = &effective(h, doc.hand.flat);
    if stage == 0 {
        let ocr = std::mem::take(&mut doc.hand.ocr);
        let saved = std::mem::take(&mut doc.hand.saved);
        let boxes: Vec<[f64; 4]> = ocr.iter().map(|l| l.bbox).collect();
        prepare(doc, o, h, &boxes);
        let texts: Vec<TextOut> = if h.text {
            saved
                .into_iter()
                .map(|mut t| {
                    t.erase = analyze_text(doc, &t.line).map(|a| a.erase).unwrap_or_default();
                    t
                })
                .collect()
        } else {
            Vec::new()
        };
        finish(doc, o, k, h, &texts);
        doc.hand.ocr = ocr;
        return;
    }
    if stage <= 1 {
        doc.q = vector::quantize(&doc.data, doc.w, doc.h);
        set_colors(doc, k, h.gradients || h.print);
    }
    if stage <= 2 || h.print {
        // Druckaufbereitung braucht die Zuordnung (und die ursprünglichen Linien)
        if h.print && doc.hand.lines.is_empty() && stage > 0 {
            // Linien wurden beim letzten Mal eingebrannt – bleiben über die Zuordnung erhalten
        }
        map_and_trace(doc, o, h);
        return;
    }
    doc.vectorize(o);
    add_texts_and_gradients(doc, h);
}

/// Passende Farbgruppe für eine Farbe (oder neue Gruppe mit fester Farbe).
fn nearest_group(doc: &mut Doc, c: [u8; 3]) -> usize {
    nearest_group_ex(doc, c, true)
}

fn nearest_group_ex(doc: &mut Doc, c: [u8; 3], allow_new: bool) -> usize {
    let cf = [c[0] as f64, c[1] as f64, c[2] as f64];
    let mut best = (f64::MAX, 0usize);
    for gi in 0..doc.groups.len() {
        if doc.groups[gi].transp {
            continue;
        }
        let g = doc.gcol(gi);
        let dd = cdist(cf, [g[0] as f64, g[1] as f64, g[2] as f64]);
        if dd < best.0 {
            best = (dd, gi);
        }
    }
    if best.0 < 14.0 || !allow_new {
        return best.1;
    }
    doc.groups.push(vector::Group { src: Vec::new(), over: Some(c), transp: false, fixed: false });
    doc.groups.len() - 1
}

/// Für jede größere Teilform prüfen, ob ein Farbverlauf sie besser beschreibt als eine Farbe.
pub fn find_gradients(doc: &mut Doc) {
    let (w, h, sc) = (doc.w, doc.h, doc.sc);
    let img: &[u8] = if doc.hand.orig.len() == w * h * 4 { &doc.hand.orig } else { &doc.data };
    let min_px = ((w * h) as f64 * 0.0004).max(120.0) as usize;
    let mut out = Vec::new();
    for (li, l) in doc.layers.iter().enumerate() {
        for (si, sp) in l.subs.iter().enumerate() {
            let polys: Vec<Vec<Pt>> = flatten(sp, 0.5).into_iter().map(|p| p.into_iter().map(|q| [q[0] * sc, q[1] * sc]).collect()).collect();
            let (mut bx0, mut by0, mut bx1, mut by1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            for p in polys.iter().flatten() {
                bx0 = bx0.min(p[0]);
                by0 = by0.min(p[1]);
                bx1 = bx1.max(p[0]);
                by1 = by1.max(p[1]);
            }
            if bx1 - bx0 < 6.0 || by1 - by0 < 6.0 {
                continue;
            }
            let (ox, oy) = (bx0.floor().max(0.0) as usize, by0.floor().max(0.0) as usize);
            let (ex, ey) = ((bx1.ceil() as usize + 1).min(w), (by1.ceil() as usize + 1).min(h));
            if ex <= ox || ey <= oy {
                continue;
            }
            let (cw, ch) = (ex - ox, ey - oy);
            let local: Vec<Vec<Pt>> = polys.iter().map(|p| p.iter().map(|q| [q[0] - ox as f64, q[1] - oy as f64]).collect()).collect();
            let mut cov = vec![0f32; cw * ch];
            fill_evenodd(&mut cov, cw, ch, &local, 1);
            // Pixel sammeln, Kantensaum auslassen
            let mut pts: Vec<(f64, f64, [f64; 3])> = Vec::new();
            for y in 1..ch.saturating_sub(1) {
                for x in 1..cw.saturating_sub(1) {
                    let q = y * cw + x;
                    if cov[q] < 0.5 || cov[q - 1] < 0.5 || cov[q + 1] < 0.5 || cov[q - cw] < 0.5 || cov[q + cw] < 0.5 {
                        continue;
                    }
                    let p = (oy + y) * w + ox + x;
                    if img[p * 4 + 3] < 128 {
                        continue;
                    }
                    pts.push(((ox + x) as f64, (oy + y) as f64, px(img, p)));
                }
            }
            if pts.len() < min_px {
                continue;
            }
            if let Some(g) = fit_gradient(&pts) {
                out.push(Grad { layer: li, sub: si, p1: [g.0[0] / sc, g.0[1] / sc], p2: [g.1[0] / sc, g.1[1] / sc], stops: g.2 });
            }
        }
    }
    doc.hand.grads = out;
}

type GradFit = (Pt, Pt, Vec<(f64, [u8; 3])>);

fn fit_gradient(pts: &[(f64, f64, [f64; 3])]) -> Option<GradFit> {
    let n = pts.len() as f64;
    let (mx, my) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
    let mut mc = [0f64; 3];
    for p in pts {
        for k in 0..3 {
            mc[k] += p.2[k] / n;
        }
    }
    // lineares Modell je Kanal: c = mc + bx*(x-mx) + by*(y-my)
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    let mut sxc = [0f64; 3];
    let mut syc = [0f64; 3];
    let mut var = 0.0;
    for p in pts {
        let (u, v) = (p.0 - mx, p.1 - my);
        sxx += u * u;
        syy += v * v;
        sxy += u * v;
        for k in 0..3 {
            let c = p.2[k] - mc[k];
            sxc[k] += u * c;
            syc[k] += v * c;
            var += c * c;
        }
    }
    let det = sxx * syy - sxy * sxy;
    if det.abs() < 1e-6 || var / n < 9.0 {
        return None; // praktisch einfarbig
    }
    let mut m = [[0f64; 2]; 2];
    for k in 0..3 {
        let bx = (sxc[k] * syy - syc[k] * sxy) / det;
        let by = (sxx * syc[k] - sxy * sxc[k]) / det;
        m[0][0] += bx * bx;
        m[0][1] += bx * by;
        m[1][1] += by * by;
    }
    // Hauptrichtung (größter Eigenvektor)
    let (a, b, c) = (m[0][0], m[0][1], m[1][1]);
    let tr = a + c;
    let disc = ((a - c) * (a - c) / 4.0 + b * b).sqrt();
    let l1 = tr / 2.0 + disc;
    let mut dir = if b.abs() > 1e-12 { [l1 - c, b] } else if a >= c { [1.0, 0.0] } else { [0.0, 1.0] };
    let dl = (dir[0] * dir[0] + dir[1] * dir[1]).sqrt();
    if dl < 1e-12 {
        return None;
    }
    dir = [dir[0] / dl, dir[1] / dl];
    let mut ts: Vec<f64> = pts.iter().map(|p| (p.0 - mx) * dir[0] + (p.1 - my) * dir[1]).collect();
    let mut sorted = ts.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let t0 = sorted[(sorted.len() as f64 * 0.02) as usize];
    let t1 = sorted[((sorted.len() as f64 * 0.98) as usize).min(sorted.len() - 1)];
    if t1 - t0 < 8.0 {
        return None;
    }
    let nb = 7usize;
    let mut acc = vec![[0f64; 4]; nb];
    for (i, p) in pts.iter().enumerate() {
        let f = ((ts[i] - t0) / (t1 - t0)).clamp(0.0, 0.9999);
        let bi = (f * nb as f64) as usize;
        for k in 0..3 {
            acc[bi][k] += p.2[k];
        }
        acc[bi][3] += 1.0;
    }
    let mut stops: Vec<(f64, [f64; 3])> = Vec::new();
    for (bi, a) in acc.iter().enumerate() {
        if a[3] < 8.0 {
            continue;
        }
        stops.push(((bi as f64 + 0.5) / nb as f64, [a[0] / a[3], a[1] / a[3], a[2] / a[3]]));
    }
    if stops.len() < 2 {
        return None;
    }
    // Fehler: flach gegen Verlauf
    let model = |f: f64| -> [f64; 3] {
        if f <= stops[0].0 {
            return stops[0].1;
        }
        for s in stops.windows(2) {
            if f <= s[1].0 {
                let k = (f - s[0].0) / (s[1].0 - s[0].0);
                return [0, 1, 2].map(|j| s[0].1[j] + (s[1].1[j] - s[0].1[j]) * k);
            }
        }
        stops[stops.len() - 1].1
    };
    let (mut ef, mut eg) = (0.0, 0.0);
    for (i, p) in pts.iter().enumerate() {
        let f = ((ts[i] - t0) / (t1 - t0)).clamp(0.0, 1.0);
        ef += cdist(p.2, mc);
        eg += cdist(p.2, model(f));
    }
    let spread = stops.iter().map(|s| cdist(s.1, stops[0].1)).fold(0.0, f64::max);
    if eg > ef * 0.72 || spread < 10.0 {
        return None;
    }
    ts.clear();
    // überflüssige Zwischenstopps entfernen (fast auf der Geraden)
    let mut keep: Vec<(f64, [f64; 3])> = vec![stops[0]];
    for i in 1..stops.len() - 1 {
        let (a, b, c) = (keep[keep.len() - 1], stops[i], stops[i + 1]);
        let k = (b.0 - a.0) / (c.0 - a.0);
        let lin = [0, 1, 2].map(|j| a.1[j] + (c.1[j] - a.1[j]) * k);
        if cdist(lin, b.1) > 3.0 {
            keep.push(b);
        }
    }
    keep.push(stops[stops.len() - 1]);
    let p1 = [mx + dir[0] * t0, my + dir[1] * t0];
    let p2 = [mx + dir[0] * t1, my + dir[1] * t1];
    Some((p1, p2, keep.into_iter().map(|(f, c)| (f, [c[0].round() as u8, c[1].round() as u8, c[2].round() as u8])).collect()))
}

/// Farbe eines Verlaufs an einer Stelle (Quellbild-Koordinaten).
pub fn grad_color(g: &Grad, p: Pt) -> [u8; 3] {
    let (dx, dy) = (g.p2[0] - g.p1[0], g.p2[1] - g.p1[1]);
    let l2 = (dx * dx + dy * dy).max(1e-9);
    let f = (((p[0] - g.p1[0]) * dx + (p[1] - g.p1[1]) * dy) / l2).clamp(0.0, 1.0);
    let s = &g.stops;
    if f <= s[0].0 {
        return s[0].1;
    }
    for i in 0..s.len() - 1 {
        if f <= s[i + 1].0 {
            let k = (f - s[i].0) / (s[i + 1].0 - s[i].0).max(1e-9);
            return [0, 1, 2].map(|j| (s[i].1[j] as f64 + (s[i + 1].1[j] as f64 - s[i].1[j] as f64) * k).round() as u8);
        }
    }
    s[s.len() - 1].1
}

/// Offene oder geschlossene Linie mit runden Enden als Fläche (für Vorschau und PNG).
pub fn stroke_line(cov: &mut [f32], w: usize, h: usize, p: &[Pt], closed: bool, bw: f64, ss: usize) {
    let r = bw / 2.0;
    if r <= 0.0 || p.len() < 2 {
        return;
    }
    let n = if closed { p.len() } else { p.len() - 1 };
    for i in 0..n {
        let (a, b) = (p[i], p[(i + 1) % p.len()]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = (dx * dx + dy * dy).sqrt();
        if l < 1e-9 {
            continue;
        }
        let nn = [-dy / l * r, dx / l * r];
        let quad = vec![[a[0] + nn[0], a[1] + nn[1]], [b[0] + nn[0], b[1] + nn[1]], [b[0] - nn[0], b[1] - nn[1]], [a[0] - nn[0], a[1] - nn[1]]];
        fill_evenodd(cov, w, h, &[quad], ss);
        if r > 0.6 {
            let oct: Vec<Pt> = (0..10).map(|k| {
                let t = k as f64 / 10.0 * std::f64::consts::TAU;
                [b[0] + r * t.cos(), b[1] + r * t.sin()]
            }).collect();
            fill_evenodd(cov, w, h, &[oct], ss);
        }
    }
}

/// Umriss einer Glyphe (Befehle) in eine Form verwandeln.
pub fn shape_from_cmds(c: Vec<Cmd>) -> Shape {
    Shape::Path(c)
}
