// SPDX-License-Identifier: MIT
//! Public records only. Change either the run generation or the live MM
//! owner without changing the selected card, directory or HOME receipt.
use super::*;
use std::cell::RefCell;

struct DuringRead {
    records: Records,
    generations: [u32; 2],
    owner: Binding,
    live: Binding,
    replace_on_confirm: bool,
    checks: RefCell<String>,
}

impl DuringRead {
    fn new(owner: Binding) -> Self {
        Self {
            records: Records::new(owner.slot, false),
            generations: [1, 1],
            owner,
            live: owner,
            replace_on_confirm: false,
            checks: RefCell::default(),
        }
    }

    fn assert_spent(&self, proof: &mut HomeBinding) {
        let mut restored = Records::new(self.owner.slot, false);
        assert!(proof.read(self.owner, &mut restored).is_none());
        assert_eq!(restored.reads, 0);
    }
}

impl Source for DuringRead {
    fn read(&mut self, node: Node, dst: &mut [u8]) -> home::Result<usize> {
        let n = self.records.read(node, dst)?;
        if node != Node::State {
            return Ok(n);
        }
        let index = match self.records.reads {
            1 => 0,
            8 => 1,
            _ => panic!("unexpected health read"),
        };
        // The extra public counter may advance while the generation stays put.
        let row = format!(
            "t_first={} error=0 finished=0 blocked=0 stop=0 count={index}\n",
            self.generations[index]
        );
        dst[..row.len()].copy_from_slice(row.as_bytes());
        Ok(row.len())
    }

    fn clocks(&self) -> Clocks {
        self.records.clocks()
    }

    fn current(&self, _: &Cut) -> bool {
        self.checks.borrow_mut().push('G');
        self.live == self.owner
    }

    fn confirm_root(&mut self) -> home::Result<()> {
        self.checks.get_mut().push('R');
        self.records.confirm_root()?;
        if self.replace_on_confirm {
            self.live.generation += 1;
        }
        Ok(())
    }
}

#[test]
fn owner_must_survive_the_final_directory_check() {
    for slot in Slot::ALL {
        let (owner, home, cut) = original(slot);
        for (case, order) in [(0, "GRG"), (1, "G"), (2, "GR"), (3, "GRG")] {
            let mut proof = HomeBinding::confirmed(owner, home, cut).unwrap();
            let mut src = DuringRead::new(owner);
            match case {
                0 => (),
                1 => src.live.generation += 1,
                2 => src.records.reject_root = true,
                _ => src.replace_on_confirm = true,
            }
            assert!(proof.read(owner, &mut src) == (case == 0).then_some(home));
            assert_eq!(src.records.reads, 8);
            assert_eq!(src.checks.borrow().as_str(), order);
            if case != 0 {
                src.assert_spent(&mut proof);
            }
        }
    }
}

#[test]
fn both_health_samples_must_match_the_pinned_run() {
    for slot in Slot::ALL {
        let (owner, home, cut) = original(slot);
        for generations in [[1, 2], [2, 1], [2, 2], [0, 0]] {
            let mut proof = HomeBinding::confirmed(owner, home, cut).unwrap();
            let mut src = DuringRead::new(owner);
            src.generations = generations;
            assert!(proof.read(owner, &mut src).is_none());
            assert_eq!(src.records.reads, 8);
            assert!(src.checks.borrow().is_empty());
            src.assert_spent(&mut proof);
        }
    }
}
