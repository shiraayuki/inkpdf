//! Brings two versions of a document together: the one open here and the
//! one another device (or program) wrote to the same file. Pages, marks and
//! layers have ids of their own, so what was added, changed or removed on
//! either side since the version both started from can be told apart.
//! Nothing either side wrote is ever dropped: where both changed the same
//! thing in different ways, both versions are kept.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use uuid::Uuid;

use crate::engine::document::{Annotation, AnnotationKind, Document, Layer, Margins, Page, PageKind, SharedPage};

/// The two versions as one.
pub struct Merged {
    pub doc: Document,
    /// How many marks and pages both sides had changed differently, and
    /// that are in `doc` twice for it.
    pub kept_twice: usize,
}

/// Merges `theirs` into `ours`. `base` is the version both come from; if it
/// isn't known, whatever only one of them has counts as added. The embedded
/// PDFs of `ours` keep their numbers.
pub fn merge(base: Option<&Document>, ours: &Document, theirs: &Document) -> Merged {
    let mut doc = Document { pages: Vec::new(), layers: Vec::new(), ..ours.clone() };
    let mut theirs = theirs.clone();
    adopt_blobs(&mut doc, ours, &mut theirs);
    let base = base.map(|base| {
        let mut base = base.clone();
        adopt_blobs(&mut doc, ours, &mut base);
        base
    });
    let mut kept_twice = 0;
    doc.pages = merge_lists(
        base.as_ref().map(|b| &b.pages[..]),
        &ours.pages,
        &theirs.pages,
        |page| page.id,
        |base, ours, theirs| merge_pages(base, ours, theirs, &mut kept_twice),
    );
    doc.layers = merge_lists(
        base.as_ref().map(|b| &b.layers[..]),
        &ours.layers,
        &theirs.layers,
        |layer: &Layer| layer.id,
        |_, ours, _| vec![ours.clone()],
    );
    if doc.layers.is_empty() {
        doc.layers = ours.layers.clone();
    }
    Merged { doc, kept_twice }
}

/// Embeds the PDFs of `other` in `doc` and has its pages refer to them
/// there; pictures `ours` has as well are shared with it, so they are
/// stored once.
fn adopt_blobs(doc: &mut Document, ours: &Document, other: &mut Document) {
    let numbers: Vec<usize> = other.sources().cloned().collect::<Vec<_>>().into_iter().map(|pdf| doc.add_source(pdf)).collect();
    let mut known: HashMap<usize, Vec<&Arc<[u8]>>> = HashMap::new();
    for picture in ours.pictures() {
        let same_size = known.entry(picture.len()).or_default();
        if !same_size.iter().any(|p| Arc::ptr_eq(p, picture)) {
            same_size.push(picture);
        }
    }
    let twin = |bytes: &Arc<[u8]>| {
        let same_size = known.get(&bytes.len())?;
        if same_size.iter().any(|p| Arc::ptr_eq(p, bytes)) {
            return None;
        }
        same_size.iter().find(|p| ***p == *bytes).map(|p| Arc::clone(p))
    };
    for page in &mut other.pages {
        // Looked at first: borrowing a shared page mutably copies it.
        if let PageKind::Pdf { source, .. } = page.kind
            && let Some(&number) = numbers.get(source)
            && number != source
            && let PageKind::Pdf { source, .. } = &mut page.kind
        {
            *source = number;
        }
        for i in 0..page.annotations.len() {
            if let AnnotationKind::Image(image) = &page.annotations[i].kind
                && let Some(bytes) = twin(&image.bytes)
                && let AnnotationKind::Image(image) = &mut page.annotations[i].kind
            {
                image.bytes = bytes;
            }
        }
    }
}

/// Merges two versions of a list whose items have ids. `both_changed` says
/// what becomes of an item that is different in all versions.
fn merge_lists<T: Clone + PartialEq>(
    base: Option<&[T]>,
    ours: &[T],
    theirs: &[T],
    id: impl Fn(&T) -> Uuid,
    mut both_changed: impl FnMut(Option<&T>, &T, &T) -> Vec<T>,
) -> Vec<T> {
    let by_id = |list: &[T]| -> HashMap<Uuid, usize> { list.iter().enumerate().map(|(i, item)| (id(item), i)).collect() };
    let (in_base, in_ours, in_theirs) = (by_id(base.unwrap_or_default()), by_id(ours), by_id(theirs));
    let was = |key: &Uuid| in_base.get(key).and_then(|&i| base?.get(i));

    // The order is that of the side that moved something; ours if both did.
    let in_all = |list: &[T]| -> Vec<Uuid> {
        let everywhere = |key: &Uuid| in_base.contains_key(key) && in_ours.contains_key(key) && in_theirs.contains_key(key);
        list.iter().map(&id).filter(everywhere).collect()
    };
    let ours_leads = base.is_none_or(|base| in_all(ours) != in_all(base));
    let (lead, other, in_lead) = if ours_leads { (ours, theirs, &in_ours) } else { (theirs, ours, &in_theirs) };

    // What only the other side has comes after what it follows there.
    let mut following: HashMap<Option<Uuid>, Vec<&T>> = HashMap::new();
    let mut after = None;
    for item in other {
        let key = id(item);
        if in_lead.contains_key(&key) {
            after = Some(key);
        } else {
            following.entry(after).or_default().push(item);
        }
    }
    // Something one side doesn't have is new, or the other took it away:
    // then it only stays if it was changed since.
    let stays = |item: &T| was(&id(item)).is_none_or(|before| before != item);

    let mut merged = Vec::with_capacity(ours.len().max(theirs.len()));
    let mut add_following = |merged: &mut Vec<T>, after: Option<Uuid>| {
        merged.extend(following.remove(&after).into_iter().flatten().filter(|item| stays(item)).cloned());
    };
    add_following(&mut merged, None);
    for item in lead {
        let key = id(item);
        match (in_ours.get(&key).map(|&i| &ours[i]), in_theirs.get(&key).map(|&i| &theirs[i])) {
            (Some(o), Some(t)) => {
                let before = was(&key);
                if o == t || before == Some(t) {
                    merged.push(o.clone());
                } else if before == Some(o) {
                    merged.push(t.clone());
                } else {
                    merged.extend(both_changed(before, o, t));
                }
            }
            _ if stays(item) => merged.push(item.clone()),
            _ => {}
        }
        add_following(&mut merged, Some(key));
    }
    merged
}

/// One page both sides changed.
fn merge_pages(base: Option<&SharedPage>, ours: &SharedPage, theirs: &SharedPage, kept_twice: &mut usize) -> Vec<SharedPage> {
    if !same_places(ours, theirs) {
        // Turned or moved about on one side: the marks of the other
        // wouldn't be where they belong.
        *kept_twice += 1;
        let mut copy = theirs.clone();
        copy.id = Uuid::new_v4();
        for annotation in &mut copy.annotations {
            annotation.id = Uuid::new_v4();
        }
        return vec![ours.clone(), copy];
    }
    let mut page = Page::clone(ours);
    if base.is_some_and(|base| base.kind == ours.kind) {
        page.kind = theirs.kind.clone();
    }
    // Room to the right and below doesn't move anything: as much as the
    // side that changed it has, or the more of both.
    let (_, _, width, height) = ours.background_rect();
    let room = |of: fn(&Margins) -> f64| match base.map(|b| of(&b.margins)) {
        Some(before) if before == of(&ours.margins) => of(&theirs.margins),
        Some(before) if before == of(&theirs.margins) => of(&ours.margins),
        _ => of(&ours.margins).max(of(&theirs.margins)),
    };
    page.margins.right = room(|m| m.right);
    page.margins.bottom = room(|m| m.bottom);
    if page.margins != ours.margins {
        page.width = page.margins.left + width + page.margins.right;
        page.height = page.margins.top + height + page.margins.bottom;
    }
    page.annotations = merge_lists(
        base.map(|b| &b.annotations[..]),
        &ours.annotations,
        &theirs.annotations,
        |a: &Annotation| a.id,
        |_, ours, theirs| {
            *kept_twice += 1;
            vec![ours.clone(), Annotation { id: Uuid::new_v4(), ..theirs.clone() }]
        },
    );
    vec![page.into()]
}

/// Whether a point on one of the pages is the same one on the other.
fn same_places(a: &Page, b: &Page) -> bool {
    let turns = |page: &Page| match page.kind {
        PageKind::Pdf { page_index, source, turns } => Some((page_index, source, turns)),
        PageKind::Blank { .. } => None,
    };
    let near = |a: f64, b: f64| (a - b).abs() < 0.01;
    let ((ax, ay, aw, ah), (bx, by, bw, bh)) = (a.background_rect(), b.background_rect());
    turns(a) == turns(b) && near(ax, bx) && near(ay, by) && near(aw, bw) && near(ah, bh)
}

/// Gives every page of `doc` that has none - they are missing in files from
/// before - or one of another page an id. The same file gets the same ids
/// wherever it is opened, or devices that share it couldn't tell its pages.
pub fn identify_pages(doc: &mut Document) {
    const NUMBERED: u128 = 0x696e_6b70_6466_8000_8000_0000_0000_0000;
    let mut taken: HashSet<Uuid> = doc.pages.iter().map(|p| p.id).collect();
    let mut seen = HashSet::new();
    for (index, page) in doc.pages.iter_mut().enumerate() {
        if page.id.is_nil() || !seen.insert(page.id) {
            let mut number = index as u128 + 1;
            while !taken.insert(Uuid::from_u128(NUMBERED | number)) {
                number += 1 << 32;
            }
            page.id = Uuid::from_u128(NUMBERED | number);
            seen.insert(page.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::document::{Color, DEFAULT_PATTERN_SPACING, PagePattern, PdfSource, TextAnnotation, TextRun};

    fn mark(text: &str) -> Annotation {
        let runs = vec![TextRun { text: text.into(), style: Default::default() }];
        Annotation { id: Uuid::new_v4(), layer: Uuid::nil(), kind: AnnotationKind::Text(TextAnnotation { x: 1.0, y: 2.0, size: 12.0, runs }) }
    }

    fn write(annotation: &mut Annotation, new: &str) {
        let AnnotationKind::Text(text) = &mut annotation.kind else { unreachable!() };
        text.runs[0].text = new.into();
    }

    fn texts(page: &Page) -> Vec<&str> {
        let text = |a: &'_ Annotation| match &a.kind {
            AnnotationKind::Text(t) => t.runs[0].text.clone().leak() as &str,
            _ => "",
        };
        page.annotations.iter().map(text).collect()
    }

    fn doc(pages: usize) -> Document {
        let mut doc = Document::new();
        for i in 0..pages {
            doc.insert_blank_page(i, 100.0, 200.0, Color::WHITE, PagePattern::Plain, DEFAULT_PATTERN_SPACING);
            doc.pages[i].annotations = vec![mark("a"), mark("b"), mark("c")];
        }
        doc
    }

    fn ids(doc: &Document) -> Vec<Uuid> {
        doc.pages.iter().map(|p| p.id).collect()
    }

    #[test]
    fn one_side_unchanged_gives_the_other() {
        let base = doc(4);
        let mut changed = base.clone();
        changed.pages.swap(0, 2);
        changed.pages.remove(1);
        changed.pages[0].annotations.remove(1);
        changed.pages[1].annotations.insert(0, mark("new"));
        changed.insert_blank_page(1, 10.0, 10.0, Color::WHITE, PagePattern::Grid, 5.0);
        changed.insert_blank_page(0, 10.0, 10.0, Color::WHITE, PagePattern::Grid, 5.0);
        for (ours, theirs) in [(&base, &changed), (&changed, &base), (&changed, &changed)] {
            let merged = merge(Some(&base), ours, theirs);
            assert_eq!((merged.doc == changed, merged.kept_twice), (true, 0));
        }
    }

    #[test]
    fn changes_of_both_come_together() {
        let base = doc(3);
        let (mut ours, mut theirs) = (base.clone(), base.clone());
        // On one page: ours removes a, theirs changes b, each adds one.
        ours.pages[0].annotations.remove(0);
        ours.pages[0].annotations.push(mark("ours"));
        write(&mut theirs.pages[0].annotations[1], "B");
        theirs.pages[0].annotations.push(mark("theirs"));
        // Whole pages: theirs moves the last to the front, ours adds one.
        let last = theirs.pages.pop().unwrap();
        theirs.pages.insert(0, last);
        ours.insert_blank_page(1, 10.0, 10.0, Color::WHITE, PagePattern::Grid, 5.0);
        let Merged { doc, kept_twice } = merge(Some(&base), &ours, &theirs);
        assert_eq!(kept_twice, 0);
        assert_eq!(ids(&doc), [base.pages[2].id, base.pages[0].id, ours.pages[1].id, base.pages[1].id]);
        let mut first = texts(&doc.pages[1]);
        assert_eq!(first[..2], ["B", "c"]);
        first.sort();
        assert_eq!(first, ["B", "c", "ours", "theirs"]);
    }

    #[test]
    fn nothing_changed_is_lost_to_a_removal_or_another_change() {
        let base = doc(2);
        let (mut ours, mut theirs) = (base.clone(), base.clone());
        write(&mut ours.pages[0].annotations[0], "ours");
        write(&mut theirs.pages[0].annotations[0], "theirs");
        // Theirs removes a page ours has written on.
        theirs.pages.remove(1);
        ours.pages[1].annotations.push(mark("late"));
        let Merged { doc, kept_twice } = merge(Some(&base), &ours, &theirs);
        assert_eq!(kept_twice, 1);
        assert_eq!(texts(&doc.pages[0]), ["ours", "theirs", "b", "c"]);
        assert_eq!(texts(&doc.pages[1]), ["a", "b", "c", "late"]);
        let all: HashSet<Uuid> = doc.pages[0].annotations.iter().map(|a| a.id).collect();
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn a_page_turned_on_one_side_and_written_on_on_the_other_is_kept_twice() {
        let base = doc(1);
        let (mut ours, mut theirs) = (base.clone(), base.clone());
        (ours.pages[0].width, ours.pages[0].height) = (200.0, 100.0);
        theirs.pages[0].annotations.push(mark("theirs"));
        let Merged { doc, kept_twice } = merge(Some(&base), &ours, &theirs);
        assert_eq!((doc.pages.len(), kept_twice), (2, 1));
        assert_eq!(doc.pages[0], ours.pages[0]);
        assert_eq!(texts(&doc.pages[1]), ["a", "b", "c", "theirs"]);
        assert_ne!(doc.pages[1].id, doc.pages[0].id);

        // Room below moves nothing: one page.
        let (mut ours, theirs) = (base.clone(), theirs);
        ours.pages[0].margins.bottom = 50.0;
        ours.pages[0].height = 250.0;
        let Merged { doc, kept_twice } = merge(Some(&base), &ours, &theirs);
        assert_eq!((doc.pages.len(), kept_twice), (1, 0));
        assert_eq!((doc.pages[0].height, doc.pages[0].margins.bottom), (250.0, 50.0));
        assert_eq!(texts(&doc.pages[0]).len(), 4);
    }

    #[test]
    fn a_copy_without_a_common_version_adds_what_is_missing() {
        let base = doc(2);
        let (mut ours, mut theirs) = (base.clone(), base.clone());
        ours.pages[0].annotations.push(mark("ours"));
        theirs.pages[0].annotations.push(mark("theirs"));
        theirs.insert_blank_page(2, 10.0, 10.0, Color::WHITE, PagePattern::Grid, 5.0);
        let Merged { doc, kept_twice } = merge(None, &ours, &theirs);
        assert_eq!((doc.pages.len(), kept_twice), (3, 0));
        let mut first = texts(&doc.pages[0]);
        first.sort();
        assert_eq!(first, ["a", "b", "c", "ours", "theirs"]);
        assert_eq!(doc.pages[1], base.pages[1]);
    }

    #[test]
    fn embedded_pdfs_are_numbered_as_in_ours() {
        let pdf = |n: u8| PdfSource { name: format!("{n}.pdf"), bytes: vec![n; 10].into() };
        let mut base = doc(1);
        base.add_source(pdf(0));
        let (mut ours, mut theirs) = (base.clone(), base.clone());
        let own = ours.add_source(pdf(1));
        ours.insert_pdf_pages(1, own, &[(10.0, 10.0)]);
        // Theirs read from a file: the same bytes, but not shared.
        theirs.source = Some(pdf(0));
        let other = theirs.add_source(pdf(2));
        theirs.insert_pdf_pages(1, other, &[(20.0, 20.0)]);
        let Merged { doc, .. } = merge(Some(&base), &ours, &theirs);
        assert_eq!(doc.sources().map(|s| s.bytes[0]).collect::<Vec<_>>(), [0, 1, 2]);
        let shown = |width: f64| {
            let page = doc.pages.iter().find(|p| p.width == width).unwrap();
            let PageKind::Pdf { source, .. } = page.kind else { unreachable!() };
            source
        };
        assert_eq!((shown(10.0), shown(20.0)), (1, 2));
        assert!(Arc::ptr_eq(&doc.source.as_ref().unwrap().bytes, &ours.source.as_ref().unwrap().bytes));
    }

    #[test]
    fn pages_without_ids_get_the_same_ones_everywhere() {
        let mut old = doc(3);
        for page in &mut old.pages {
            page.id = Uuid::nil();
        }
        let mut again = old.clone();
        identify_pages(&mut old);
        identify_pages(&mut again);
        assert_eq!(ids(&old), ids(&again));
        // A page added in front, and one of them twice.
        let mut more = old.clone();
        more.insert_blank_page(0, 1.0, 1.0, Color::WHITE, PagePattern::Plain, 20.0);
        let twice = more.pages[1].clone();
        more.pages.push(twice);
        more.pages[2].id = Uuid::nil();
        identify_pages(&mut more);
        assert_eq!(more.pages[1].id, old.pages[0].id);
        assert_eq!(ids(&more).into_iter().collect::<HashSet<_>>().len(), 5);
    }
}
