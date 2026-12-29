//! Plain text subscribers also need the exact source version at admission
//! and when the child returns. No app or patrol is required on either side.
use super::*;
use ledger::EventId;
use nuo_persistence::config::Notify;

async fn publish(db: &PersistenceHandle, source: &Schedule, seconds: i64, summary: &str) {
    let mut cursor = Cursor::load(db, source).await.unwrap();
    cursor.record.claim(source, at(seconds)).unwrap();
    let reply = serde_json::json!({"findings":[item("stock-a1", summary, "high")]});
    cursor
        .record
        .finish(source, at(seconds), Outcome::Succeeded, reply.to_string())
        .unwrap();
    cursor.commit(db).await.unwrap();
}

async fn subscriber(db: &PersistenceHandle) -> (Schedule, Worker) {
    let source = observing("stock", Notify::Off);
    publish(db, &source, 100, "Initial reading").await;
    let mut target = plan("check");
    target.at = None;
    target.on_change = Some(source.id.clone());
    let worker = Worker {
        config: config(vec![source.clone(), target.clone()]),
        db: db.clone(),
        plan: target,
        execute: Arc::new(|_, _| async { Ok("unexpected dispatch".into()) }.boxed()),
        slots: Arc::new(Semaphore::new(1)),
        changes: broadcast::Sender::new(1),
        notices: mpsc::channel(1).0,
        stop: CancellationToken::new(),
    };
    (source, worker)
}

async fn select(worker: &Worker) -> Dispatch {
    let row = Record::new(&worker.plan, at(100));
    let event = worker.pending_event(&row).await.unwrap().unwrap();
    assert_eq!(event.id, EventId::Change(1));
    let mut request = Dispatch::new(&worker.plan);
    request.evidence = event.guard;
    request.prompt.push_str(&event.evidence.unwrap());
    assert!(request.prompt.contains("Initial reading"));
    request
}

#[tokio::test]
async fn queued_text_subscriber_rechecks_the_source_plan_and_batch() {
    let (_dir, db) = db();
    let (source, mut worker) = subscriber(&db).await;
    let dispatched = Arc::new(AtomicUsize::new(0));
    let count = dispatched.clone();
    worker.execute = Arc::new(move |_, _| {
        count.fetch_add(1, Ordering::SeqCst);
        async { Ok("unexpected dispatch".into()) }.boxed()
    });
    let old_plan = select(&worker).await;
    worker.config.write().await.schedules[0].prompt = "Revised inventory policy".into();
    assert_eq!(worker.execute_claim(old_plan).await.0, Outcome::Cancelled);
    worker.config.write().await.schedules[0] = source.clone();

    let old_batch = select(&worker).await;
    publish(&db, &source, 160, "New reading").await;
    assert_eq!(worker.execute_claim(old_batch).await.0, Outcome::Cancelled);
    assert_eq!(dispatched.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn text_subscriber_discards_a_reply_if_its_batch_was_replaced_in_flight() {
    let (_dir, db) = db();
    let (source, mut worker) = subscriber(&db).await;
    let request = select(&worker).await;
    let mut row = Record::new(&worker.plan, at(100));
    row.claim_event(&worker.plan, EventId::Change(1), at(100))
        .unwrap();
    worker.execute = Arc::new(move |_, _| {
        let db = db.clone();
        let source = source.clone();
        async move {
            publish(&db, &source, 160, "New reading").await;
            Ok("STALE_REVIEW".into())
        }
        .boxed()
    });
    let (outcome, text) = worker.execute_claim(request).await;
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(!text.contains("STALE_REVIEW"));
    row.finish(&worker.plan, at(161), outcome, text).unwrap();
    assert_eq!(row.consumed, Some(EventId::Change(1)));
    let next = worker.pending_event(&row).await.unwrap().unwrap();
    assert_eq!(next.id, EventId::Change(2));
    assert!(next.evidence.unwrap().contains("New reading"));
}
