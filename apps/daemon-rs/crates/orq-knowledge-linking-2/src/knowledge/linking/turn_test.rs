//! Port of apps/daemon/src/knowledge/linking/turn.test.ts
//!
//! The turn the graphs share: one graph does LLM work at a time, runs go before rounds across graphs, and runs wait for each other in the order they
//! asked.
use super::*;

type Log = Rc<RefCell<Vec<String>>>;

/// A graph's linking, as the turn sees it: what it wants when told the turn is free, and what it was told.
struct Member {
    turn: Rc<KnowledgeLinkingTurn>,
    id: &'static str,
    log: Log,
    /// What it still wants when the turn comes free (`None`: nothing any more).
    wants: Cell<Option<KnowledgeLinkingTurnKind>>,
    this: std::rc::Weak<Member>,
}
impl KnowledgeLinkingTurnMember for Member {
    fn graph_id(&self) -> &str {
        self.id
    }
    fn graph_name(&self) -> String {
        self.id.to_uppercase()
    }
    fn yield_round(&self) {
        self.log.borrow_mut().push(format!("{}: yield", self.id));
    }
    fn turn_free(&self, kind: KnowledgeLinkingTurnKind) {
        self.log.borrow_mut().push(format!("{}: free for a {kind}", self.id));
        if self.wants.get() == Some(kind) {
            let this: Rc<dyn KnowledgeLinkingTurnMember> = self.this.upgrade().unwrap();
            self.turn.take(&this, kind);
        }
    }
}

/// The member twice: as the turn takes it, and with its `wants`.
fn member(turn: &Rc<KnowledgeLinkingTurn>, id: &'static str, log: &Log) -> (Rc<dyn KnowledgeLinkingTurnMember>, Rc<Member>) {
    let member = Rc::new_cyclic(|this| Member { turn: turn.clone(), id, log: log.clone(), wants: Cell::new(None), this: this.clone() });
    (member.clone(), member)
}

fn behind(graph_id: &str, name: &str) -> Option<KnowledgeLinkingBehind> {
    Some(KnowledgeLinkingBehind { graph_id: graph_id.into(), name: name.into() })
}

const RUN: KnowledgeLinkingTurnKind = KnowledgeLinkingTurnKind::Run;
const ROUND: KnowledgeLinkingTurnKind = KnowledgeLinkingTurnKind::Round;

/// one graph at a time: a second graph's run waits, is told whom it waits behind, and starts when the turn is free
#[rt::test]
async fn a_second_graphs_run_waits_and_starts_when_the_turn_is_free() {
    let turn = Rc::new(KnowledgeLinkingTurn::new());
    let log = Log::default();
    let (main, _) = member(&turn, "main", &log);
    let (legal, legal_wants) = member(&turn, "legal", &log);

    assert!(turn.take(&main, RUN));
    assert!(turn.take(&main, RUN), "the holder already has it");
    assert!(!turn.take(&legal, RUN));
    assert_eq!(turn.run_waits_behind(&legal), behind("main", "MAIN"));
    assert_eq!(turn.run_waits_behind(&main), None);
    assert!(log.borrow().is_empty(), "a run is not asked to yield to another run");

    legal_wants.wants.set(Some(RUN));
    turn.release(&main);
    assert_eq!(*log.borrow(), ["legal: free for a run"]);
    assert!(!turn.take(&main, RUN), "the turn is Legal's now");
    assert_eq!(turn.run_waits_behind(&main), behind("legal", "LEGAL"));
}

/// runs go before rounds, across graphs: a run asks another graph's round to end, and a waiting round starts only after the waiting runs
#[rt::test]
async fn runs_go_before_rounds_across_graphs() {
    let turn = Rc::new(KnowledgeLinkingTurn::new());
    let log = Log::default();
    let (main, _) = member(&turn, "main", &log);
    let (legal, legal_wants) = member(&turn, "legal", &log);
    let (notes, notes_wants) = member(&turn, "notes", &log);

    assert!(turn.take(&main, ROUND));
    assert!(!turn.take(&notes, ROUND));
    assert!(!turn.take(&legal, RUN));
    assert_eq!(*log.borrow(), ["main: yield"], "the round in progress is asked to end; the waiting round is not a holder");

    // Main's round ended: Legal's run goes first, though the other round asked before it.
    legal_wants.wants.set(Some(RUN));
    notes_wants.wants.set(Some(ROUND));
    turn.release(&main);
    assert_eq!(*log.borrow(), ["main: yield", "legal: free for a run"]);
    // Legal's run is over: now the round.
    turn.release(&legal);
    assert_eq!(*log.borrow(), ["main: yield", "legal: free for a run", "notes: free for a round"]);
    assert!(!turn.take(&main, RUN));
    assert_eq!(log.borrow().last().unwrap(), "notes: yield");
}

/// runs wait in the order they asked; a waiter that no longer wants the turn is passed over; a graph that is gone neither holds nor waits
#[rt::test]
async fn runs_wait_in_the_order_they_asked() {
    let turn = Rc::new(KnowledgeLinkingTurn::new());
    let log = Log::default();
    let (a, _) = member(&turn, "a", &log);
    let (b, _) = member(&turn, "b", &log);
    let (c, _) = member(&turn, "c", &log);
    let (d, d_wants) = member(&turn, "d", &log);

    assert!(turn.take(&a, RUN));
    for waiter in [&b, &c, &d] {
        assert!(!turn.take(waiter, RUN));
    }
    // B has nothing to link any more; C was deleted; D still wants its run.
    turn.leave(&c);
    d_wants.wants.set(Some(RUN));
    turn.release(&a);
    assert_eq!(*log.borrow(), ["b: free for a run", "d: free for a run"]);
    assert!(!turn.take(&a, RUN), "D holds the turn");

    // The holder's graph is deleted: the turn is free again.
    turn.leave(&d);
    assert!(turn.take(&b, RUN));
}

/// a daemon that is stopping gives the turn to nobody: a graph whose linking stops does not start another graph's run
#[rt::test]
async fn a_stopping_daemon_gives_the_turn_to_nobody() {
    let turn = Rc::new(KnowledgeLinkingTurn::new());
    let log = Log::default();
    let (main, _) = member(&turn, "main", &log);
    let (legal, legal_wants) = member(&turn, "legal", &log);
    assert!(turn.take(&main, RUN));
    assert!(!turn.take(&legal, RUN));
    legal_wants.wants.set(Some(RUN));

    turn.close();
    turn.leave(&main);
    assert!(log.borrow().is_empty(), "the waiting graph is not told the turn is free");
    assert!(!turn.take(&legal, RUN));
}
