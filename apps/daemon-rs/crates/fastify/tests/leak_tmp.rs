use fastify::*;
use std::rc::Rc;
use std::cell::RefCell;
#[test]
fn leak() {
    rt::runtime::run_test(false, async {
        let app = Fastify::new(Default::default());
        let kept = Rc::new(RefCell::new(vec![]));
        let k = kept.clone();
        app.get("/", move |request: Request, reply: Reply| {
            k.borrow_mut().push((request.raw().socket().unwrap().downgrade(), reply.raw().socket().unwrap().downgrade()));
            async move { reply.send("x") }
        });
        app.inject("/").await.unwrap();
        for _ in 0..5 { rt::time::sleep(1).await; }
        let k = kept.borrow();
        println!("LEAK req {} res {}", k[0].0.upgrade().is_some(), k[0].1.upgrade().is_some());
        assert!(k[0].0.upgrade().is_none() && k[0].1.upgrade().is_none());
    });
}
