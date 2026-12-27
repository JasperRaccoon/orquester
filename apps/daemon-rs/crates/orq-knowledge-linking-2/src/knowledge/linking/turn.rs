//! Port of apps/daemon/src/knowledge/linking/turn.ts
//!
//! Knowledge Graph linking: one graph does LLM work at a time (spec docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Linking
//! across graphs").
//!
//! Every graph has its own linking service; they share one turn, so the "worker sessions at once" setting still bounds the total. A linking run and an
//! idle round (pair checks, concept merge checks, cluster names, summaries) both need the turn.
//!
//! - **Runs go before rounds, across graphs too.** A run that wants the turn while another graph's round holds it asks that round to end (its chats
//!   finish their task), as a run ends its own graph's round. A round takes the turn only while no graph's run waits for it.
//! - Runs wait for each other in the order they asked.
//! - The holder keeps the turn until it releases it: a run from its start to its end, pauses for a usage limit or a missing account included (every
//!   graph uses the same accounts).
//!
//! Taking the turn is synchronous, and a release wakes the waiting runs first, in order, then the waiting rounds: a member's `turn_free` takes the turn
//! before it returns when it still wants it.
use orq_api_5::api_pkg::KnowledgeLinkingBehind;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

rt::string_enum! {
    /// The work a member wants the turn for.
    pub enum KnowledgeLinkingTurnKind { Run = "run", Round = "round" }
}

/// One graph's linking service, as the turn sees it. The turn may call it from inside its own calls, and it may call the turn back.
pub trait KnowledgeLinkingTurnMember {
    fn graph_id(&self) -> &str;
    /// The graph's name now (a waiting graph's status names the holder).
    fn graph_name(&self) -> String;
    /// Another graph's run wants the turn: end the idle round in progress (or being put together).
    fn yield_round(&self);
    /// The turn is free: take it now if `kind` of work is still wanted.
    fn turn_free(&self, kind: KnowledgeLinkingTurnKind);
}

struct Holder {
    member: Rc<dyn KnowledgeLinkingTurnMember>,
    kind: KnowledgeLinkingTurnKind,
}

fn includes(waiters: &[Rc<dyn KnowledgeLinkingTurnMember>], member: &Rc<dyn KnowledgeLinkingTurnMember>) -> bool {
    waiters.iter().any(|waiter| Rc::ptr_eq(waiter, member))
}

/// The turn. Members are told apart by identity: always pass the same `Rc`. No borrow is held while a member is called.
#[derive(Default)]
pub struct KnowledgeLinkingTurn {
    holder: RefCell<Option<Holder>>,
    run_waiters: RefCell<Vec<Rc<dyn KnowledgeLinkingTurnMember>>>,
    round_waiters: RefCell<Vec<Rc<dyn KnowledgeLinkingTurnMember>>>,
    closed: Cell<bool>,
}
impl KnowledgeLinkingTurn {
    pub fn new() -> Self {
        Self::default()
    }
    /// True when `member` holds the turn now (it took it, or already had it); else it waits and is told when it is free. Nobody waits while the turn is
    /// free (a release asks every waiter), so a free turn is simply taken.
    pub fn take(&self, member: &Rc<dyn KnowledgeLinkingTurnMember>, kind: KnowledgeLinkingTurnKind) -> bool {
        if self.closed.get() {
            return false;
        }
        let other = match &mut *self.holder.borrow_mut() {
            Some(holder) if !Rc::ptr_eq(&holder.member, member) => Some((holder.member.clone(), holder.kind)),
            holder => {
                match holder {
                    None => *holder = Some(Holder { member: member.clone(), kind }),
                    Some(holder) if kind == KnowledgeLinkingTurnKind::Run => holder.kind = kind,
                    Some(_) => {}
                }
                None
            }
        };
        let Some((holder, held_for)) = other else {
            self.forget(member);
            return true;
        };
        if !includes(&self.waiters(kind).borrow(), member) {
            self.waiters(kind).borrow_mut().push(member.clone());
        }
        if kind == KnowledgeLinkingTurnKind::Run && held_for == KnowledgeLinkingTurnKind::Round {
            holder.yield_round();
        }
        false
    }
    /// `member` is done (or has nothing to do after all): the waiting runs are told first, in order, then the rounds.
    pub fn release(&self, member: &Rc<dyn KnowledgeLinkingTurnMember>) {
        if !self.held_by(member) {
            return;
        }
        self.holder.replace(None);
        self.wake();
    }
    /// `member` is gone (its graph was closed or deleted): it neither holds nor waits.
    pub fn leave(&self, member: &Rc<dyn KnowledgeLinkingTurnMember>) {
        self.forget(member);
        self.release(member);
    }
    /// The daemon is stopping: nobody takes the turn any more, and nobody is told it is free. A graph whose linking stops must not start another
    /// graph's run on its way out.
    pub fn close(&self) {
        self.closed.set(true);
        self.holder.replace(None);
        self.run_waiters.borrow_mut().clear();
        self.round_waiters.borrow_mut().clear();
    }
    /// The graph `member`'s run waits behind, or `None` when it does not wait for a run.
    pub fn run_waits_behind(&self, member: &Rc<dyn KnowledgeLinkingTurnMember>) -> Option<KnowledgeLinkingBehind> {
        let holder = self.holder.borrow().as_ref().map(|holder| holder.member.clone())?;
        if !includes(&self.run_waiters.borrow(), member) || Rc::ptr_eq(&holder, member) {
            return None;
        }
        Some(KnowledgeLinkingBehind { graph_id: holder.graph_id().to_owned(), name: holder.graph_name() })
    }

    fn waiters(&self, kind: KnowledgeLinkingTurnKind) -> &RefCell<Vec<Rc<dyn KnowledgeLinkingTurnMember>>> {
        match kind {
            KnowledgeLinkingTurnKind::Run => &self.run_waiters,
            KnowledgeLinkingTurnKind::Round => &self.round_waiters,
        }
    }
    fn held_by(&self, member: &Rc<dyn KnowledgeLinkingTurnMember>) -> bool {
        self.holder.borrow().as_ref().is_some_and(|holder| Rc::ptr_eq(&holder.member, member))
    }
    fn forget(&self, member: &Rc<dyn KnowledgeLinkingTurnMember>) {
        for waiters in [&self.run_waiters, &self.round_waiters] {
            waiters.borrow_mut().retain(|waiter| !Rc::ptr_eq(waiter, member));
        }
    }
    fn wake(&self) {
        if self.closed.get() {
            return;
        }
        // Each waiter is asked once per release, runs before rounds, in the order they asked. One that takes the turn ends the asking; one that does not
        // take it no longer wants it.
        for &kind in KnowledgeLinkingTurnKind::ALL {
            let waiters = self.waiters(kind);
            let asked = waiters.borrow().clone();
            for member in asked {
                if self.holder.borrow().is_some() {
                    return;
                }
                if !includes(&waiters.borrow(), &member) {
                    continue;
                }
                member.turn_free(kind);
                if self.held_by(&member) {
                    return;
                }
                waiters.borrow_mut().retain(|waiter| !Rc::ptr_eq(waiter, &member));
            }
        }
    }
}

#[cfg(test)]
#[path = "turn_test.rs"]
mod turn_test;
