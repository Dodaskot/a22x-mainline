// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use Slot::{One, Two};

const fn card(n: u8) -> [u8; 10] {
    [0x98, 1, 2, 3, 4, 5, 6, 7, 8, n]
}
/// Two cards of one operator differ in the last digits alone.
const A: [u8; 10] = card(1);
const B: [u8; 10] = card(2);
const C: [u8; 10] = card(3);

struct Phone {
    root: PathBuf,
    choices: Choices,
    networks: [u32; 2],
    volte: [bool; 2],
    data: Slot,
    inside: [Option<[u8; 10]>; 2],
}

impl Phone {
    fn new(networks: [u32; 2], volte: [bool; 2]) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("a22x-cards-{}-{n}", std::process::id()));
        fs::create_dir_all(root.join(FILE).parent().unwrap()).unwrap();
        Self {
            choices: Self::read(&root),
            root,
            networks,
            volte,
            data: One,
            inside: [None; 2],
        }
    }

    fn read(root: &Path) -> Choices {
        Choices::load(root, fs::metadata(root).unwrap().uid())
    }

    /// These cards are in the phone after a new start, and everything which
    /// is asked for is done. Networks, VoLTE and data of each slot then.
    fn start(&mut self, inside: [Option<[u8; 10]>; 2]) -> ([u32; 2], [bool; 2], Slot) {
        self.choices = Self::read(&self.root);
        self.inside = inside;
        self.turn();
        self.turn();
        (self.networks, self.volte, self.data)
    }

    fn turn(&mut self) {
        let keys = self
            .inside
            .map(|c| c.map(|c| self.choices.key(&c).unwrap()));
        for slot in Slot::ALL {
            let i = slot as usize;
            let Some(key) = &keys[i] else { continue };
            self.networks[i] = self.choices.networks(slot, key, self.networks[i]);
            self.choices.keep_networks(slot, key, self.networks[i]);
            self.volte[i] = self.choices.volte(slot, key, self.volte[i], true);
            self.choices.keep_volte(slot, key, self.volte[i]);
        }
        let keys = [keys[0].as_deref(), keys[1].as_deref()];
        if let Some(slot) = self.choices.data(self.data, keys) {
            self.data = slot;
        }
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn everything_follows_the_cards_when_they_change_places() {
    // The files of an older version belong to the cards in the phone.
    let mut p = Phone::new([14, 30], [true, false]);
    let first = ([14, 30], [true, false], One);
    let second = ([30, 14], [false, true], Two);
    for _ in 0..3 {
        assert_eq!(p.start([Some(A), Some(B)]), first);
        assert_eq!(p.start([Some(B), Some(A)]), second);
    }
}

#[test]
fn a_new_card_starts_with_everything_beside_and_instead_of_another() {
    let mut p = Phone::new([6, 2], [false, false]);
    p.start([Some(A), Some(B)]);
    assert_eq!(p.start([Some(C), Some(B)]), ([30, 2], [true, false], One));
    assert_eq!(p.start([Some(A), Some(C)]), ([6, 30], [false, true], One));
}

#[test]
fn a_card_which_comes_back_has_its_choices_in_either_slot() {
    for (slot, back) in [(One, One), (One, Two), (Two, One), (Two, Two)] {
        let mut networks = [30; 2];
        networks[slot as usize] = 6;
        let mut p = Phone::new(networks, [true; 2]);
        let mut inside = [Some(B); 2];
        inside[slot as usize] = Some(A);
        p.data = slot;
        p.start(inside);
        // Taken out: the only card stands in, and no choice is changed.
        let mut alone = inside;
        alone[slot as usize] = None;
        assert_eq!(p.start(alone).2, slot);
        // B may have moved as well, and A comes into this or that slot.
        let mut again = [Some(B); 2];
        again[back as usize] = Some(A);
        let (networks, _, data) = p.start(again);
        assert_eq!((networks[back as usize], data), (6, back));
    }
}

#[test]
fn a_new_choice_of_the_data_replaces_the_old_one() {
    let mut p = Phone::new([30; 2], [true; 2]);
    p.start([Some(A), Some(B)]);
    p.data = Two;
    assert_eq!(p.start([Some(A), Some(B)]).2, Two);
    assert_eq!(p.start([Some(B), Some(A)]).2, One);
    // B is gone, and another card is where the choice points to.
    assert_eq!(p.start([Some(C), Some(A)]).2, One);
    p.data = Two;
    assert_eq!(p.start([Some(C), Some(A)]).2, Two);
    assert_eq!(p.start([Some(A), Some(C)]).2, One);
}

#[test]
fn a_card_which_cannot_be_read_changes_nothing() {
    let mut p = Phone::new([14, 30], [false, true]);
    p.start([Some(A), Some(B)]);
    let before = fs::read_to_string(p.root.join(FILE)).unwrap();
    assert_eq!(p.start([None, None]), ([14, 30], [false, true], One));
    assert_eq!(fs::read_to_string(p.root.join(FILE)).unwrap(), before);
}

#[test]
fn the_file_names_no_card_and_a_damaged_one_is_replaced() {
    let mut p = Phone::new([14, 2], [true, false]);
    p.start([Some(A), Some(B)]);
    let path = p.root.join(FILE);
    let text = fs::read_to_string(&path).unwrap();
    let digits = A.iter().map(|b| format!("{b:02x}")).collect::<String>();
    assert!(!text.contains(&digits) && text.starts_with("CARDS-v1\n"));
    let key = p.choices.key(&A).unwrap();
    let name = public_name(&key);
    assert!(name.len() == 32 && !text.contains(&name));
    assert_ne!(name, public_name(&p.choices.key(&B).unwrap()));
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    for bad in [
        String::new(),
        text.replace("v1", "v2"),
        text[..text.len() - 1].to_owned(),
        text.replace(" 14 ", " 15 "),
        text.replace("data 1", "data 3"),
        format!("{text}x\n"),
    ] {
        assert!(Cards::decode(&bad).is_none());
        fs::write(&path, bad).unwrap();
        // As after an update: the slots keep what they have.
        let now = ([14, 2], [true, false], One);
        assert_eq!(p.start([Some(A), Some(B)]), now);
    }
}

#[test]
fn the_networks_of_the_first_version_are_taken_over() {
    let mut p = Phone::new([14, 30], [true; 2]);
    p.start([Some(A), Some(B)]);
    let cards = p.choices.cards.clone().unwrap();
    let old: Vec<_> = cards.networks.iter().flatten().cloned().collect();
    let text = format!(
        "{OLD_HEADER}\n{}\n{}\n{}\n{} 14\n{} 30\n",
        cards.salt, old[0], old[1], old[0], old[1]
    );
    fs::remove_file(p.root.join(FILE)).unwrap();
    let path = p.root.join(OLD_FILE);
    fs::write(&path, text).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(p.start([Some(B), Some(A)]).0, [30, 14]);
}

#[test]
fn the_oldest_card_without_a_choice_makes_room() {
    let mut p = Phone::new([30; 2], [false, true]);
    p.start([Some(A), Some(B)]);
    for n in 0..60 {
        let mut other = B;
        other[1] = n;
        assert!(p.start([Some(other), Some(B)]).1[0]);
    }
    assert_eq!(p.start([Some(A), Some(B)]).1, [false, true]);
    assert_eq!(p.choices.cards.as_ref().unwrap().rows.len(), CARDS);
}
