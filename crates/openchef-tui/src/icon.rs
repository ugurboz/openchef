//! OpenChef's icon (D-045): the stage tree at three levels, drawn with the same glyphs.
//! The welcome screen lights it node by node; `openchef version` prints it lit.

/// The seven nodes in post-order, the order they light (left leaves, left branch, …).
const ORDER: [usize; 7] = [3, 4, 1, 5, 6, 2, 0];
/// Each node's column (heap order) on a 13-column grid.
const COLUMNS: [usize; 7] = [6, 2, 10, 0, 4, 8, 12];

/// The icon as five lines with the first `lit` nodes (post-order, `0..=7`) lit (`●`);
/// the next one is current (`◉`), the rest open (`○`). `lit >= 7` is the whole tree.
#[must_use]
pub fn lines(lit: usize) -> [String; 5] {
    let glyph = |node: usize| {
        let at = ORDER.iter().position(|n| *n == node).unwrap_or(0);
        match at.cmp(&lit) {
            std::cmp::Ordering::Less => '●',
            std::cmp::Ordering::Equal => '◉',
            std::cmp::Ordering::Greater => '○',
        }
    };
    let row = |nodes: &[usize]| {
        let mut cells = [' '; 13];
        for n in nodes {
            cells[COLUMNS[*n]] = glyph(*n);
        }
        cells.iter().collect::<String>().trim_end().to_owned()
    };
    [
        row(&[0]),
        "  ╭───┴───╮".to_owned(),
        row(&[1, 2]),
        "╭─┴─╮   ╭─┴─╮".to_owned(),
        row(&[3, 4, 5, 6]),
    ]
}

#[cfg(test)]
mod tests {
    use super::lines;

    #[test]
    fn the_tree_lights_in_post_order() {
        assert_eq!(
            lines(0),
            [
                "      ○",
                "  ╭───┴───╮",
                "  ○       ○",
                "╭─┴─╮   ╭─┴─╮",
                "◉   ○   ○   ○"
            ]
        );
        assert_eq!(
            lines(3)[2],
            "  ●       ○",
            "both left leaves, then their parent"
        );
        assert_eq!(lines(7)[0], "      ●");
        assert!(
            lines(7)
                .iter()
                .all(|l| !l.contains('○') && !l.contains('◉'))
        );
    }
}
