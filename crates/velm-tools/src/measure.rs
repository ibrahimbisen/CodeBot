use std::iter::once;

use vellum_doc::StyledText;
use vellum_table::{Intrinsic, Measure, StyledText as CellText, TextStyle};

pub const LEADING: f64 = 1.36;
const LIST_STEP: f64 = 1.5;
const CARET_ROOM: f64 = 0.1;
const LONGEST_LINE: f64 = 40.0;
const ROUNDING: f64 = 1e-6;

const REGULAR: [u16; 95] = [
    281, 288, 466, 633, 642, 982, 644, 300, 365, 365, 501, 662, 288, 460, 288, 360, 631, 367, 610, 618, 646, 593, 620,
    515, 619, 620, 288, 302, 662, 662, 662, 511, 966, 690, 654, 730, 722, 601, 561, 746, 743, 269, 571, 672, 565, 903,
    753, 765, 639, 765, 644, 642, 521, 744, 639, 900, 682, 566, 629, 365, 310, 365, 471, 490, 323, 562, 612, 571, 612,
    583, 370, 613, 591, 242, 242, 549, 242, 876, 591, 600, 612, 612, 392, 528, 327, 591, 547, 818, 546, 547, 552, 426,
    333, 426, 662,
];
const BOLD: [u16; 95] = [
    237, 338, 531, 649, 655, 1016, 672, 318, 395, 377, 559, 679, 334, 468, 334, 388, 674, 392, 630, 646, 676, 622, 649,
    531, 651, 649, 334, 343, 679, 679, 679, 560, 1016, 747, 662, 740, 722, 607, 567, 750, 747, 281, 584, 719, 565, 932,
    762, 771, 648, 777, 657, 655, 540, 732, 688, 953, 738, 595, 664, 395, 337, 377, 487, 510, 365, 581, 630, 588, 630,
    596, 398, 632, 623, 271, 271, 580, 271, 913, 623, 613, 630, 630, 415, 560, 366, 623, 583, 850, 580, 585, 573, 487,
    372, 469, 679,
];

fn advance(c: char, bold: bool) -> f64 {
    let ascii = if bold { &BOLD } else { &REGULAR };
    let known = u32::from(c).checked_sub(0x20).and_then(|at| ascii.get(at as usize)).copied();
    let thousandths = known.unwrap_or(match c {
        '\u{2018}' | '\u{2019}' => 220,
        '\u{201C}' | '\u{201D}' => 395,
        '\u{2013}' => 500,
        '\u{0}'..='\u{10FF}' => 620,
        _ => 1000,
    });
    f64::from(thousandths) / 1000.0
}

fn rows(line: impl Iterator<Item = (char, bool)>, room: f64) -> (usize, f64) {
    let room = room + ROUNDING;
    let (mut rows, mut widest, mut used, mut gap, mut word) = (1, 0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    for (c, bold) in line.chain(once((' ', false))) {
        if c != ' ' {
            word += advance(c, bold);
            continue;
        }
        if word > 0.0 {
            if used > 0.0 && used + gap + word > room {
                rows += 1;
                widest = widest.max(used);
                used = word;
            } else {
                used += gap + word;
            }
            if used > room {
                let over = (used / room).ceil() - 1.0;
                rows += over as usize;
                widest = room;
                used -= over * room;
            }
            gap = 0.0;
            word = 0.0;
        }
        gap += advance(' ', bold);
    }
    (rows, widest.max(used))
}

pub fn extent(text: &str, size: f64, bold: bool, wrap: Option<f64>) -> (f64, f64) {
    let room = wrap.map_or(f64::INFINITY, |wrap| (wrap / size).max(1.0));
    let (count, widest) = text
        .split('\n')
        .map(|line| rows(line.chars().map(|c| (c, bold)), room))
        .fold((0, 0.0_f64), |(count, widest), (rows, wide)| (count + rows, widest.max(wide)));
    (widest * size, count as f64 * size * LEADING)
}

pub fn styled(text: &StyledText, size: f64, wrap: Option<f64>) -> (f64, f64) {
    let room = wrap.map_or(f64::INFINITY, |wrap| wrap / size);
    let mut lines: Vec<Vec<(char, bool)>> = vec![Vec::new()];
    for (c, bold) in text.spans().iter().flat_map(|span| span.text.chars().map(|c| (c, span.style.bold))) {
        if c == '\n' {
            lines.push(Vec::new());
        } else if let Some(line) = lines.last_mut() {
            line.push((c, bold));
        }
    }
    let (count, widest) = lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let block = text.block(index);
            let steps = f64::from(block.indent) + if block.list.is_some() { 1.0 } else { 0.0 };
            let (rows, wide) = rows(line.into_iter(), (room - steps * LIST_STEP).max(1.0));
            (rows, wide + steps * LIST_STEP)
        })
        .fold((0, 0.0_f64), |(count, widest), (rows, wide)| (count + rows, widest.max(wide)));
    (widest * size, count as f64 * size * LEADING)
}

pub fn text_box(text: &StyledText, size: f64, wide: Option<f64>) -> (f64, f64) {
    let width = wide.unwrap_or_else(|| (styled(text, size, None).0 + CARET_ROOM * size).min(LONGEST_LINE * size));
    (width, styled(text, size, Some(width)).1)
}

pub struct Cells;

impl Measure for Cells {
    fn intrinsic(&mut self, content: &CellText, style: &TextStyle) -> Intrinsic {
        let words = content.to_plain();
        let longest = words
            .split_whitespace()
            .map(|word| extent(word, style.font_size, style.bold, None).0)
            .fold(0.0, f64::max);
        Intrinsic::new(longest, extent(&words, style.font_size, style.bold, None).0)
    }

    fn height(&mut self, content: &CellText, style: &TextStyle, width: f64) -> f64 {
        extent(&content.to_plain(), style.font_size, style.bold, Some(width)).1
    }
}
