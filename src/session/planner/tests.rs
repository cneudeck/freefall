use super::*;
use crate::{
    backend::Backend,
    protocol::Trace,
    session::{self, ControlCommand, Peer},
};
use axum::{Json, Router, routing::post};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use clap::Parser;
use serde_json::Value;
use tokio::{net::TcpListener, sync::mpsc};

type Review = (Value, oneshot::Sender<String>);

async fn fake_model(
    session: &mut Session<'_>,
    interval_seconds: u64,
) -> Result<mpsc::UnboundedReceiver<Review>> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    session
        .planner_client()
        .unwrap()
        .set(reqwest::Client::builder().no_proxy().build()?)
        .expect("Each connection starts with a fresh client slot");
    let planner = session.planner.as_mut().unwrap();
    planner.model.endpoint = Some(format!("http://{}/responses", listener.local_addr()?));
    planner.state.get_mut().unwrap().config.interval_seconds = interval_seconds;
    let (send, requests) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/responses",
        post(move |Json(request): Json<Value>| async move {
            let (answer, response) = oneshot::channel();
            let _ = send.send((request, answer));
            response.await.unwrap_or_default()
        }),
    );
    tokio::spawn(axum::serve(listener, app).into_future());
    Ok(requests)
}

fn response(name: &str, memory: &str, text: &str) -> String {
    let mut args = json!({"memory":memory});
    if name != "wait_for_update" || !text.is_empty() {
        args["text"] = json!(text);
    }
    tool_response(name, args)
}

fn tool_response(name: &str, args: Value) -> String {
    let message = json!({"type":"response.output_item.done","item":{
        "type":"function_call","name":name,"call_id":format!("call_{name}"),"arguments":args.to_string()
    }});
    format!(
        "event: response.output_item.done\r\ndata: {message}\r\n\r\ndata: {{\"type\":\"response.completed\"}}\n\n"
    )
}

fn plan(orders: &str) -> String {
    tool_response(
        "set_plan",
        json!({
            "memory":"Two items", "text":orders, "queue":["Check priority", "Read status"]
        }),
    )
}

fn priorities(items: &[&str]) -> String {
    tool_response(
        "update_queue",
        json!({"memory":"Work in progress", "queue":items}),
    )
}

#[test]
fn queues_are_bounded_and_each_objective_is_validated() -> Result<()> {
    let full = priorities(&["é".repeat(240).as_str(); 6]);
    assert_eq!(codex::decode(full.as_bytes())?.queue.len(), 6);
    for invalid in [
        priorities(&[]),
        priorities(&["item"; 7]),
        priorities(&[" ", "Read"]),
        priorities(&["a", &"b".repeat(241)]),
        priorities(&["Read", "First\nSecond"]),
        priorities(&["Read", "@ff local"]),
        response("set_plan", "Missing queue", "Read"),
        tool_response(
            "update_queue",
            json!({"memory":"", "text":"New orders", "queue":["Read"]}),
        ),
        tool_response(
            "message_skydive",
            json!({"memory":"", "text":"Hi", "queue":["Read"]}),
        ),
    ] {
        assert!(codex::decode(invalid.as_bytes()).is_err(), "{invalid}");
    }
    Ok(())
}

#[test]
fn only_complete_valid_tool_calls_can_reach_skydive() {
    let complete = response("set_directive", "First step", "Check the queue");
    let (partial, end) = complete.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        codex::decode(complete.as_bytes()).unwrap().tool,
        Tool::SetDirective
    );
    for stream in [
        partial.to_string(),
        end.to_string(),
        format!("{partial}\n\n{complete}"),
        complete.replace("function_call", "message"),
        complete.replace(
            r#""type":"function_call""#,
            r#""type":"function_call","status":"incomplete""#,
        ),
        complete.replace(
            r#""type":"response.completed""#,
            r#""type":"response.completed","response":{"status":"failed"}"#,
        ),
        complete.replace("call_set_directive", ""),
        complete.replace("response.completed", "response.incomplete"),
        response("set_directive", "", "   "),
        response("set_directive", "", "First\nSecond"),
        response("message_skydive", "", "@ff test"),
        response("set_directive", "", &"a".repeat(481)),
        response("wait_for_update", "", "Unrequested advice"),
        response("finish_task", &"a".repeat(1601), "Finished"),
        response("click", "", "Direct action"),
    ] {
        assert!(codex::decode(stream.as_bytes()).is_err());
    }
}

#[test]
fn a_preamble_is_not_an_instruction_and_only_opaque_reasoning_is_replayed() -> Result<()> {
    let preamble = json!({"type":"response.output_item.done","item":{
        "type":"message","role":"assistant","phase":"commentary",
        "content":[{"type":"output_text","text":"I'll check this."}]
    }});
    let reasoning = json!({"type":"response.output_item.done","item":{
        "type":"reasoning","summary":[{"type":"summary_text","text":"Checking"}],
        "encrypted_content":"opaque"
    }});
    let complete = response("set_directive", "Queue visible", "Read the first row");
    let stream = format!("data: {preamble}\n\ndata: {reasoning}\n\n{complete}");
    let call = codex::decode(stream.as_bytes())?;
    assert_eq!(call.text, "Read the first row");
    let exchange = call.into_exchange("Sent");
    assert_eq!(exchange.len(), 3);
    assert_eq!(
        exchange[0],
        json!({"type":"reasoning","summary":[],"encrypted_content":"opaque"})
    );
    assert_eq!(exchange[1]["type"], "function_call");
    assert_eq!(exchange[2]["call_id"], exchange[1]["call_id"]);
    assert!(codex::decode(stream.replace("commentary", "final_answer").as_bytes()).is_err());
    assert!(codex::decode(stream.replace("output_text", "refusal").as_bytes()).is_err());
    Ok(())
}

async fn incoming(peer: &Peer, event: Value) -> Result<()> {
    peer.incoming
        .send(json!({"kind":"dc_recv","raw":event.to_string()}))
        .await
}

async fn accept(peer: &Peer, event: &Value) -> Result<()> {
    assert_eq!(event["type"], "input.text.append");
    assert!(event["event_id"].is_string() && event["submission_id"].is_string());
    incoming(
        peer,
        json!({"type":"input.accepted","client_event_id":event["event_id"]}),
    )
    .await
}

async fn next_event(peer: &mut Peer) -> Result<Value> {
    loop {
        match peer.outgoing.recv().await.context("Peer ended")? {
            Packet::Frame(_, delivery) => {
                delivery
                    .transmit(async { Ok::<_, anyhow::Error>(()) })
                    .await?
            }
            Packet::Json(packet) if packet["kind"] == "dc_send" => {
                return Ok(packet["event"].clone());
            }
            _ => {}
        }
    }
}

async fn next_review(
    peer: &mut Peer,
    requests: &mut mpsc::UnboundedReceiver<Review>,
) -> Result<(Value, Value, oneshot::Sender<String>)> {
    loop {
        let packet = peer.outgoing.recv().await.context("Peer ended")?;
        let Packet::Frame(frame, delivery) = packet else {
            panic!("Unexpected message while waiting for a review")
        };
        let sampled = delivery.sample.is_some();
        assert!(requests.try_recv().is_err());
        delivery
            .transmit(async { Ok::<_, anyhow::Error>(()) })
            .await?;
        if sampled {
            let jpeg = frame.into_jpeg_bytes()?;
            let (body, reply) = requests.recv().await.context("Missing review")?;
            assert_eq!(body["store"], false);
            assert_eq!(body["tool_choice"], "required");
            assert_eq!(body["parallel_tool_calls"], false);
            let content = &body["input"].as_array().unwrap().last().unwrap()["content"];
            assert_eq!(
                content[1]["image_url"],
                format!("data:image/jpeg;base64,{}", BASE64_STANDARD.encode(jpeg))
            );
            let context = serde_json::from_str(content[0]["text"].as_str().unwrap())?;
            return Ok((context, body, reply));
        }
    }
}

async fn notice(log: &mut mpsc::UnboundedReceiver<SessionEvent>, needle: &str) {
    loop {
        if matches!(log.recv().await.unwrap(), SessionEvent::Planner(status) if status.text.contains(needle))
        {
            return;
        }
    }
}

async fn next_activity(log: &mut mpsc::UnboundedReceiver<SessionEvent>) -> Value {
    loop {
        if let SessionEvent::PlannerActivity(view) = log.recv().await.unwrap() {
            return json!(view);
        }
    }
}

#[tokio::test]
async fn parent_directs_and_hears_skydive_without_blocking_commands() -> Result<()> {
    let mut opts = Options::parse_from([
        "freefall",
        "--planner",
        "--prompt",
        "Sort the queue",
        "--context",
        "Do not submit",
        "--planner-meta-prompt",
        "High priority first",
        "--planner-reasoning-effort",
        "high",
        "--planner-service-tier",
        "fast",
    ]);
    opts.set_session_context(Some("Temporary constraint".into()));
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 0).await?;
    let (observer, mut log) = mpsc::unbounded_channel();
    let session = session.with_observer(observer);
    let drive = async {
        let Packet::Frame(_, first) = peer.outgoing.recv().await.unwrap() else {
            panic!()
        };
        assert!(first.sample.is_none());
        first.transmit(async { Ok::<_, anyhow::Error>(()) }).await?;
        incoming(&peer, json!({"type":"session.created"})).await?;
        let (context, first, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(context["session_context"], "Do not submit");
        assert_eq!(context["session_notes"], "Temporary constraint");
        assert_eq!(context["task"]["goal"], "Sort the queue");
        assert!(
            first["instructions"]
                .as_str()
                .unwrap()
                .contains("High priority first")
        );
        assert!(!context.to_string().contains("High priority first"));
        assert_eq!(first["tools"].as_array().unwrap().len(), 3);
        assert_eq!(first["reasoning"]["effort"], "high");
        assert_eq!(first["service_tier"], "priority");
        let early = json!({"op":"ready","command_id":"before","command":{"type":"computer.click","x":310,"y":360}});
        incoming(&peer, json!({"type":"computer.commands","updates":[early]})).await?;
        assert_eq!(
            next_event(&mut peer).await?["results"][0]["status"],
            "failed"
        );
        answer
            .send(response("set_directive", "Queue open", "Group by priority"))
            .unwrap();
        let event = next_event(&mut peer).await?;
        assert_eq!(event["text"], "[Planner] Directive: Group by priority");
        let (_, body, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(body["instructions"], first["instructions"]);
        assert_eq!(body["input"][0]["name"], "set_directive");
        assert_eq!(body["input"][1]["type"], "function_call_output");
        assert_eq!(body["input"][1]["call_id"], body["input"][0]["call_id"]);
        let tools: Vec<_> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| {
                assert_eq!(tool["strict"], true);
                tool["name"].as_str().unwrap()
            })
            .collect();
        assert_eq!(
            tools,
            [
                "set_directive",
                "ask_user",
                "finish_task",
                "message_skydive",
                "wait_for_update"
            ]
        );
        accept(&peer, &event).await?;
        accept(&peer, &event).await?;
        let received = next_activity(&mut log).await;
        assert_eq!(received["directive"]["accepted"], true);
        assert_eq!(received["reports"], json!([]));
        for label in ["Sorting", "[To Planner] Which queue?", "Waiting"] {
            incoming(
                &peer,
                json!({"type":"computer.label.updated","title":label}),
            )
            .await?;
        }
        let typed = json!({"op":"ready","command_id":"a","command":{"type":"computer.text","text":"do not forward"}});
        incoming(&peer, json!({"type":"computer.commands","updates":[typed,typed,
            {"op":"ready","command_id":"b","command":{"type":"computer.ink","tool":"text1","text":"[To Planner] Two queues visible","points":[[10,10]]}},
            {"op":"ready","command_id":"c","command":{"type":"unsupported"}}
        ]})).await?;
        let ack = next_event(&mut peer).await?;
        assert_eq!(ack["type"], "computer.command.results");
        assert_eq!(ack["results"].as_array().unwrap().len(), 3);
        assert_eq!(
            next_activity(&mut log).await["reports"][0]["text"],
            "Which queue?"
        );
        assert_eq!(
            next_activity(&mut log).await,
            json!({
                "goal":"Sort the queue","latest_update":null,"directive_number":1,
                "directive":{"text":"Group by priority","accepted":true},"message":null,
                "reports":[
                    {"directive_number":1,"text":"Two queues visible"},
                    {"directive_number":1,"text":"Which queue?"}
                ]
            })
        );
        answer
            .send(response("wait_for_update", "Checking", ""))
            .unwrap();
        let (context, _, answer) = next_review(&mut peer, &mut requests).await?;
        let task = &context["task"];
        assert_eq!(task["memory"], "Checking");
        assert_eq!(
            ageless(&task["directive"]),
            json!({"text":"Group by priority","accepted":true})
        );
        assert_eq!(task["progress"]["succeeded"], 2);
        assert_eq!(task["progress"]["failed"], 1);
        assert_eq!(
            task["progress"]["observations"],
            json!([{"label":"Sorting"}, {"label":"Waiting"}])
        );
        assert_eq!(
            ageless(&task["progress"]["reports"]),
            json!([
                {"queue_number":0,"directive_number":1,"text":"Which queue?"},
                {"queue_number":0,"directive_number":1,"text":"Two queues visible"}
            ])
        );
        assert_eq!(task["progress"]["new_reports"], 2);
        assert!(!context.to_string().contains("do not forward"));
        answer
            .send(response(
                "message_skydive",
                "Two queues",
                "Use the one on the left",
            ))
            .unwrap();
        let message = next_event(&mut peer).await?;
        assert_eq!(
            message["text"],
            "[Planner] Message: Use the one on the left"
        );
        accept(&peer, &message).await?;
        assert_eq!(
            next_activity(&mut log).await["message"],
            json!({"text":"Use the one on the left","accepted":true})
        );
        let (context, _, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(
            ageless(&context["task"]["directive"]),
            ageless(&task["directive"])
        );
        assert_eq!(context["task"]["progress"]["new_reports"], 0);
        assert_eq!(
            context["task"]["last_message"]["text"],
            "Use the one on the left"
        );
        answer
            .send(response("set_directive", "Sorted", "Group by priority"))
            .unwrap();
        let (context, _, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(context["task"]["memory"], "Sorted");
        assert_eq!(context["task"]["last_message"]["accepted"], true);
        answer
            .send(response("finish_task", "", "Queue sorted"))
            .unwrap();
        assert_eq!(next_event(&mut peer).await?["text"], HOLD);
        notice(&mut log, "Queue sorted").await;
        let Packet::Frame(_, frame) = peer.outgoing.recv().await.unwrap() else {
            panic!()
        };
        assert!(frame.sample.is_none());
        peer.incoming.send(json!({"kind":"dc_closed"})).await
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(session.run(&mut backend, events), drive)
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn continuous_reviews_deliver_a_whole_queue_and_trace_silent_turns() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--planner-mode",
        "continuous",
        "--context",
        "The list is on the left",
        "--planner-brief",
        "Escalate exceptions after five cases",
        "--prompt",
        "Inspect the list",
    ]);
    let offer = crate::sandbox::SCREEN.session(&opts).to_string();
    assert!(offer.contains("The list is on the left"));
    assert!(!offer.contains("Escalate exceptions"));
    let file = tempfile::NamedTempFile::new()?;
    let trace = Trace::open(Some(file.path()))?;
    let mut backend = Backend::open(&opts).await?;
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 0).await?;
    let (observer, mut log) = mpsc::unbounded_channel();
    let session = session.with_observer(observer);
    let drive = async {
        incoming(&peer, json!({"type":"session.created"})).await?;
        let (first_context, first, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(
            first_context["planner_brief"],
            "Escalate exceptions after five cases"
        );
        assert_eq!(first_context["session_context"], "The list is on the left");
        assert!(
            !first["instructions"]
                .as_str()
                .unwrap()
                .contains("Escalate exceptions")
        );
        let tools = |body: &Value| {
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(tools(&first), ["set_plan", "ask_user", "finish_task"]);
        assert_eq!(
            first["tools"][0]["parameters"]["required"],
            json!(["memory", "text", "queue", "routine"])
        );
        answer.send(plan("Read only")).unwrap();
        let initial = next_event(&mut peer).await?;
        assert_eq!(
            initial["text"],
            "[Planner] Directive: Read only Queue: 1. Check priority 2. Read status"
        );
        accept(&peer, &initial).await?;
        let accepted = next_activity(&mut log).await;
        assert_eq!(accepted["directive"]["accepted"], true);
        assert_eq!(accepted["queue"]["accepted"], true);

        // The next frame may have been sent before the receipt.
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        answer
            .send(response("wait_for_update", "Checked first row", ""))
            .unwrap();
        let (context, body, answer) = next_review(&mut peer, &mut requests).await?;
        assert!(tools(&body).contains(&json!("update_queue")));
        assert!(context["input_idle_seconds"].is_u64());
        assert_eq!(context["planner_brief"], first_context["planner_brief"]);
        assert_eq!(context["task"]["memory"], "Checked first row");
        assert_eq!(ageless(&context["task"]["queue"]), accepted["queue"]);
        answer
            .send(priorities(&["Read status", "Compare rows"]))
            .unwrap();
        let update = next_event(&mut peer).await?;
        assert_eq!(
            update["text"],
            "[Planner] Directive: Read only Queue: 1. Read status 2. Compare rows"
        );
        assert_ne!(update["event_id"], initial["event_id"]);
        accept(&peer, &update).await?;
        let revised = next_activity(&mut log).await;
        assert_eq!(revised["directive_number"], 1);
        assert_eq!(revised["directive"], accepted["directive"]);
        assert_eq!(revised["queue"]["text"], "1. Read status\n2. Compare rows");
        assert_eq!(revised["queue"]["accepted"], true);
        peer.incoming.send(json!({"kind":"dc_closed"})).await
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(session.run(&mut backend, events), drive)
    })
    .await??;
    let reviews = std::fs::read_to_string(file.path())?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|line| line["dir"] == "planner")
        .collect::<Vec<_>>();
    assert_eq!(reviews.len(), 3);
    assert_eq!(
        reviews[0]["event"]["queue"],
        json!(["Check priority", "Read status"])
    );
    assert_eq!(reviews[1]["event"]["tool"], "wait_for_update");
    assert_eq!(reviews[1]["event"]["memory"], "Checked first row");
    assert!(reviews[1]["event"]["sent_event_id"].is_null());
    assert!(reviews[2]["event"]["sent_event_id"].is_string());
    Ok(())
}

#[tokio::test]
async fn queue_edits_keep_in_flight_commands_but_new_orders_revoke_them() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--planner-mode",
        "continuous",
        "--prompt",
        "Test selections",
    ]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    session.freshness.record_delivery(0);
    let planner = session.planner.as_ref().unwrap();
    let apply = |s: String| planner.apply(codex::decode(s.as_bytes())?, 0, 0);
    assert!(apply(response("set_directive", "", "Click now")).is_err());
    let (tx, rx) = mpsc::channel(3);
    let mut receive = Box::pin(session.receive(events, tx));
    incoming(&peer, json!({"type":"session.created"})).await?;
    let event = apply(plan("Select in order"))?.event.unwrap();
    let id = event["event_id"].as_str().unwrap();
    assert!(apply(priorities(&["Blue"])).is_err());
    assert!(!planner.permits(Some(id)));
    accept(&peer, &event).await?;
    incoming(
        &peer,
        json!({"type":"computer.commands","updates":[
            {"op":"begin","command_id":"streamed","command_type":"computer.click"},
            {"op":"ready","command_id":"queued","command":{"type":"computer.click","x":310,"y":360}}
        ]}),
    )
    .await?;
    assert!(futures_util::poll!(&mut receive).is_pending());
    assert_eq!(rx.len(), 1);
    let update = apply(priorities(&["Blue"]))?;
    assert!(!update.release && planner.permits(Some(id)));
    let queue = update.event.unwrap();
    assert!(!planner.permits(queue["event_id"].as_str()));
    incoming(&peer, json!({"type":"computer.commands","updates":[
        {"op":"ready","command_id":"streamed","command":{"type":"computer.click","x":960,"y":480}}
    ]})).await?;
    accept(&peer, &queue).await?;
    peer.incoming.send(json!({"kind":"dc_closed"})).await?;
    receive.await?;
    assert!(apply(priorities(&["Blue"]))?.event.is_none());
    assert!(planner.permits(Some(id)));
    assert!(planner.label("[To Planner] Blue is blocked"));
    let stale = priorities(&["Select blue now"]);
    assert!(apply(stale)?.event.is_none());
    assert!(planner.permits(Some(id)));
    let fresh = codex::decode(priorities(&["Green"]).as_bytes())?;
    assert!(planner.apply(fresh, 1, 1)?.event.is_some());
    session.commands(&mut backend, rx, false).await?;
    for cmd in ["queued", "streamed"] {
        let result = next_event(&mut peer).await?;
        assert_eq!(result["results"][0]["command_id"], cmd);
        assert_eq!(result["results"][0]["status"], "succeeded");
    }
    let changed = apply(plan("Inspect only"))?;
    assert!(changed.release && !planner.permits(Some(id)));
    assert!(!planner.accepted(queue["event_id"].as_str().unwrap()));
    assert!(planner.directive_id().is_none());
    assert!(planner.accepted(changed.event.unwrap()["event_id"].as_str().unwrap()));
    session.submit_text("/planner pause").await?;
    assert_eq!(next_event(&mut peer).await?["text"], HOLD);
    assert!(planner.directive_id().is_none());
    assert!(
        planner
            .state
            .lock()
            .unwrap()
            .task
            .as_ref()
            .unwrap()
            .queue
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn repeated_sleep_polls_overlap_but_gesture_timing_stays_relative() -> Result<()> {
    for mode in [None, Some("step"), Some("continuous")] {
        check_poll_timing(mode).await?;
    }
    Ok(())
}

async fn check_poll_timing(mode: Option<&str>) -> Result<()> {
    let mut args = vec!["freefall", "--prompt", "Test polling"];
    if let Some(mode) = mode {
        args.extend(["--planner", "--planner-mode", mode]);
    }
    let opts = Options::parse_from(args);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    session.freshness.record_delivery(0);
    incoming(&peer, json!({"type":"session.created"})).await?;
    if let Some(planner) = &session.planner {
        let orders = if mode == Some("step") {
            response("set_directive", "Check the screen", "Watch the buttons")
        } else {
            plan("Watch the buttons")
        };
        let event = planner.apply(codex::decode(orders.as_bytes())?, 0, 0)?;
        accept(&peer, &event.event.unwrap()).await?;
    }
    let sleep =
        |id, ms| json!({"op":"ready","command_id":id,"command":{"type":"computer.sleep","ms":ms}});
    for i in 0..6 {
        incoming(
            &peer,
            json!({"type":"computer.commands","updates":[sleep(i.to_string(), 200)]}),
        )
        .await?;
    }
    incoming(
        &peer,
        json!({"type":"computer.commands","updates":[
            sleep("before".into(), 80),
            {"op":"ready","command_id":"click","command":{"type":"computer.click","x":310,"y":360}}
        ]}),
    )
    .await?;
    incoming(
        &peer,
        json!({"type":"computer.commands","updates":[sleep("after".into(), 80)]}),
    )
    .await?;
    peer.incoming.send(json!({"kind":"dc_closed"})).await?;
    let (tx, rx) = mpsc::channel(8);
    session.receive(events, tx).await?;
    let drive = async {
        let mut results = vec![];
        for _ in 0..8 {
            let event = next_event(&mut peer).await?;
            results.extend_from_slice(event["results"].as_array().unwrap());
        }
        assert_eq!(results.len(), 9);
        assert!(results.iter().all(|r| r["status"] == "succeeded"));
        let time = |i: usize| results[i]["timestamp"].as_u64().unwrap();
        assert!(time(0) >= 190_000);
        assert!(time(5) - time(0) < 800_000, "polling sleeps accumulated");
        assert!(time(6) - time(5) >= 75_000);
        assert!(time(8) - time(7) >= 75_000);
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(session.commands(&mut backend, rx, false), drive)
    })
    .await??;
    assert_eq!(backend.step, 2);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn held_modifiers_and_explicit_waits_do_not_overlap() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--planner-mode",
        "continuous",
        "--prompt",
        "Test timing",
    ]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    // This backend stores modifiers until a key or mouse action needs them.
    backend.use_desktop_input_for_tests();
    let (session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    session.freshness.record_delivery(0);
    let planner = session.planner.as_ref().unwrap();
    let orders = planner.apply(codex::decode(plan("Test timing").as_bytes())?, 0, 0)?;
    incoming(&peer, json!({"type":"session.created"})).await?;
    accept(&peer, &orders.event.unwrap()).await?;
    let commands = [
        json!({"type":"computer.hold","key":"ctrl"}),
        json!({"type":"computer.sleep","ms":60}),
        json!({"type":"computer.sleep","ms":60}),
        json!({"type":"computer.release","key":"ctrl"}),
        json!({"type":"computer.wait","ms":60}),
        json!({"type":"computer.wait","ms":60}),
    ];
    let (tx, rx) = mpsc::channel(commands.len());
    for (i, command) in commands.iter().enumerate() {
        incoming(
            &peer,
            json!({"type":"computer.commands","updates":[
                {"op":"ready","command_id":i.to_string(),"command":command}
            ]}),
        )
        .await?;
    }
    peer.incoming.send(json!({"kind":"dc_closed"})).await?;
    session.receive(events, tx).await?;
    session.commands(&mut backend, rx, false).await?;
    let mut last = 0;
    for command in commands {
        let response = next_event(&mut peer).await?;
        let result = &response["results"][0];
        assert_eq!(result["status"], "succeeded");
        let timestamp = result["timestamp"].as_u64().unwrap();
        if command.get("ms").is_some() {
            assert!(timestamp - last >= 55_000);
        }
        last = timestamp;
    }
    Ok(())
}

#[tokio::test]
async fn typed_corrections_pause_and_questions_stay_with_the_parent() -> Result<()> {
    let opts = Options::parse_from(["freefall", "--planner", "--bar"]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 3600).await?;
    let (observer, mut log) = mpsc::unbounded_channel();
    let session = session.with_observer(observer);
    let (tx, control) = mpsc::channel(8);
    let submit = |text: &str| tx.send(ControlCommand::SubmitText(text.to_owned()));
    let drive = async {
        incoming(&peer, json!({"type":"session.created"})).await?;
        peer.ready.wait_for(|r| *r).await?;
        let Packet::Frame(_, first) = peer.outgoing.recv().await.unwrap() else {
            panic!()
        };
        assert!(first.sample.is_none());
        first.transmit(async { Ok::<_, anyhow::Error>(()) }).await?;
        submit("Inspect these rows").await?;
        let (_, _, pending) = next_review(&mut peer, &mut requests).await?;
        submit("Only use the first row").await?;
        let (context, _, answer) = next_review(&mut peer, &mut requests).await?;
        let _ = pending.send(response("set_directive", "old", "Stale guidance"));
        tx.send(ControlCommand::PlannerReview(
            ReviewChange::IntervalSeconds(120),
        ))
        .await?;
        loop {
            if matches!(
                log.recv().await.unwrap(),
                SessionEvent::PlannerReview(ReviewChange::IntervalSeconds(120))
            ) {
                break;
            }
        }
        assert_eq!(
            context["task"]["updates"],
            json!(["Only use the first row"])
        );
        assert_eq!(context["task"]["memory"], "");
        answer
            .send(response("ask_user", "First row", "Which column?"))
            .unwrap();
        notice(&mut log, "Which column?").await;
        submit("/planner reports off").await?;
        submit("/planner status").await?;
        loop {
            if let SessionEvent::Planner(status) = log.recv().await.unwrap() {
                assert!(status.awaiting_reply && status.text.contains("Which column?"));
                assert!(!status.review_on_report);
                break;
            }
        }
        submit("The second column").await?;
        let (context, body, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(body["input"][0]["name"], "ask_user");
        assert_eq!(context["task"]["updates"][1], "The second column");
        assert_eq!(context["task"]["memory"], "First row");
        answer
            .send(response("set_directive", "Read only", "Read B1"))
            .unwrap();
        let first = next_event(&mut peer).await?;
        accept(&peer, &first).await?;
        submit("/planner pause").await?;
        assert_eq!(next_event(&mut peer).await?["text"], HOLD);
        submit("Now inspect C1").await?;
        submit("/planner resume").await?;
        let (context, _, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(context["task"]["goal"], "Inspect these rows");
        assert_eq!(context["task"]["updates"][2], "Now inspect C1");
        assert!(context["task"]["directive"].is_null());
        answer
            .send(response("set_directive", "", "Read C1"))
            .unwrap();
        let second = next_event(&mut peer).await?;
        assert_ne!(second["event_id"], first["event_id"]);
        accept(&peer, &first).await?;
        incoming(&peer, json!({"type":"computer.commands","updates":[
            {"op":"ready","command_id":"late","command":{"type":"computer.click","x":310,"y":360}}
        ]})).await?;
        assert_eq!(
            next_event(&mut peer).await?["results"][0]["status"],
            "failed"
        );
        accept(&peer, &second).await?;
        tx.send(ControlCommand::UpdateSessionContext("No edits".into()))
            .await?;
        assert_eq!(next_event(&mut peer).await?["text"], HOLD);
        let (context, _, stale) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(context["session_notes"], "No edits");
        tx.send(ControlCommand::UpdateSessionContext("  ".into()))
            .await?;
        let (context, _, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(context["session_notes"], "");
        let _ = stale.send(response("set_directive", "", "Stale notes"));
        answer
            .send("data: {\"type\":\"response.failed\"}\n\n".into())
            .unwrap();
        notice(&mut log, "Review failed").await;
        submit("/planner resume").await?;
        let (context, _, pending) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(context["task"]["goal"], "Inspect these rows");
        incoming(&peer, json!({"type":"computer.safety.started"})).await?;
        incoming(
            &peer,
            json!({"type":"computer.safety.finished","outcome":"blocked"}),
        )
        .await?;
        loop {
            if matches!(log.recv().await.unwrap(), SessionEvent::Status { text, .. } if text.starts_with("Blocked"))
            {
                break;
            }
        }
        let _ = pending.send(response("set_directive", "old", "Stale guidance"));
        submit("Another goal").await?;
        let (context, body, _pending) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(context["task"]["goal"], "Another goal");
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
        tx.send(ControlCommand::Disconnect).await?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(
            session.run_with_control(&mut backend, events, Some(control)),
            drive
        )
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn a_lost_capture_discards_advice_without_waiving_the_interval() -> Result<()> {
    let opts = Options::parse_from(["freefall", "--planner", "--prompt", "Review the queue"]);
    let trace = Trace::default();
    let backend = Backend::open(&opts).await?;
    let (mut session, _events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 15).await?;
    let planner = session.planner.as_ref().unwrap();
    let start = Instant::now();
    let mut last_review = None;
    let drive = async {
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        *session.freshness.delivered.lock().unwrap() = None;
        answer
            .send(response("set_directive", "stale", "Stale guidance"))
            .unwrap();
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = session.frames() => panic!("Frame loop ended early: {result:?}"),
            result = async {
                let mut agent = None;
                tokio::try_join!(planner.review(&session, &mut last_review, &mut agent), drive)
            } => result,
        }
    })
    .await??;
    let last = last_review.unwrap();
    assert!(last >= start);
    assert!(futures_util::poll!(Box::pin(planner.wait_for_review(last))).is_pending());
    assert!(
        planner
            .state
            .lock()
            .unwrap()
            .task
            .as_ref()
            .unwrap()
            .memory
            .is_empty()
    );
    while let Ok(packet) = peer.outgoing.try_recv() {
        assert!(matches!(packet, Packet::Frame(..)));
    }
    Ok(())
}

#[tokio::test]
async fn explicit_reports_wake_the_parent_and_prevent_stale_completion() -> Result<()> {
    let opts = Options::parse_from(["freefall", "--planner", "--prompt", "Sort the queue"]);
    let planner = Planner::new(&opts).unwrap();
    let call = |name, text| codex::decode(response(name, "", text).as_bytes());
    let directive = planner
        .apply(call("set_directive", "Read the first row")?, 0, 0)?
        .event
        .unwrap();
    let id = directive["event_id"].as_str().unwrap();
    planner.accepted(id);
    let last = Instant::now() - Duration::from_secs(6);
    let mut wait = Box::pin(planner.wait_for_review(last));
    planner.label("Reading");
    assert!(futures_util::poll!(&mut wait).is_pending());
    planner.label("[To Planner] This row is locked");
    timeout(Duration::from_secs(1), wait).await?;
    assert!(futures_util::poll!(Box::pin(planner.wait_for_review(Instant::now()))).is_pending());
    assert!(
        planner
            .apply(call("finish_task", "Done")?, 0, 0)?
            .notice
            .is_none()
    );
    assert!(planner.permits(Some(id)));
    planner.apply(call("set_directive", "Check the next row")?, 1, 0)?;
    assert!(!planner.permits(Some(id)));
    assert!(futures_util::poll!(Box::pin(planner.wait_for_review(last))).is_pending());
    Ok(())
}

#[tokio::test]
async fn changing_review_timing_keeps_work_active_and_reports_unread() -> Result<()> {
    let opts = Options::parse_from(["freefall", "--planner", "--prompt", "Sort the queue"]);
    let trace = Trace::default();
    let backend = Backend::open(&opts).await?;
    let (session, _, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let planner = session.planner.as_ref().unwrap();
    let call =
        codex::decode(response("set_directive", "First step", "Inspect the queue").as_bytes())?;
    let event = planner.apply(call, 0, 0)?.event.unwrap();
    let id = event["event_id"].as_str().unwrap();
    planner.accepted(id);
    let last = Instant::now() - Duration::from_secs(10);
    let mut wait = Box::pin(planner.wait_for_review(last));
    assert!(futures_util::poll!(&mut wait).is_pending());
    session.submit_text("/planner reports off").await?;
    planner.label("[To Planner] Queue open");
    assert!(futures_util::poll!(&mut wait).is_pending());
    for bad in [
        "interval 4",
        "interval 3601",
        "interval never",
        "reports no",
        "interval 5 more",
    ] {
        session.submit_text(&format!("/planner {bad}")).await?;
    }
    assert_eq!(
        planner.state.lock().unwrap().review_at(last),
        last + Duration::from_secs(15)
    );
    session.submit_text("/planner interval 8").await?;
    timeout(Duration::from_secs(1), wait).await?;
    session.submit_text("/planner interval 3600").await?;
    let mut wait = Box::pin(planner.wait_for_review(last));
    assert!(futures_util::poll!(&mut wait).is_pending());
    session.submit_text("/planner reports on").await?;
    timeout(Duration::from_secs(1), wait).await?;
    assert!(planner.permits(Some(id)));
    assert!(peer.outgoing.try_recv().is_err());
    let state = planner.state.lock().unwrap();
    let task = state.task.as_ref().unwrap();
    assert_eq!(task.progress.new_reports, 1);
    assert!(task.updates.is_empty());
    assert_eq!(task.memory, "First step");
    Ok(())
}

#[tokio::test]
async fn a_longer_interval_can_defer_a_frame_before_the_request_starts() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--prompt",
        "Check the queue",
        "--planner-interval",
        "5",
    ]);
    let trace = Trace::default();
    let backend = Backend::open(&opts).await?;
    let (session, _, _peer) = session::pair(&opts, &trace, &backend.capture);
    let planner = session.planner.as_ref().unwrap();
    let prior = Instant::now() - Duration::from_secs(8);
    let mut last = Some(prior);
    let mut agent = None;
    let mut review = Box::pin(planner.review(&session, &mut last, &mut agent));
    assert!(futures_util::poll!(&mut review).is_pending());
    let frame = planner.state.lock().unwrap().requested.take().unwrap();
    session.submit_text("/planner interval 90").await?;
    session.freshness.record_delivery(0);
    frame.send((0, vec![])).unwrap();
    review.await?;
    assert_eq!(last, Some(prior));
    Ok(())
}

#[tokio::test]
async fn replacing_a_directive_invalidates_already_queued_actions() -> Result<()> {
    let opts = Options::parse_from(["freefall", "--planner", "--prompt", "Test selections"]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    session.freshness.record_delivery(0);
    let planner = session.planner.as_ref().unwrap();
    let directive = |text| -> Result<Value> {
        let call = codex::decode(response("set_directive", "", text).as_bytes())?;
        Ok(planner.apply(call, 0, 0)?.event.unwrap())
    };
    assert!(
        planner
            .apply(codex::decode(plan("New orders").as_bytes())?, 0, 0)
            .is_err()
    );
    let (tx, rx) = mpsc::channel(2);
    let mut receive = Box::pin(session.receive(events, tx));
    incoming(&peer, json!({"type":"session.created"})).await?;
    accept(&peer, &directive("Click Blue")?).await?;
    incoming(
        &peer,
        json!({"type":"computer.commands","updates":[
            {"op":"begin","command_id":"streamed","command_type":"computer.text"},
            {"op":"ready","command_id":"old","command":{"type":"computer.click","x":960,"y":480}},
            {"op":"ready","command_id":"release","command":{"type":"computer.release"}}
        ]}),
    )
    .await?;
    assert!(futures_util::poll!(&mut receive).is_pending());
    assert_eq!(rx.len(), 1);

    assert!(
        planner
            .apply(codex::decode(priorities(&["New item"]).as_bytes())?, 0, 0)
            .is_err()
    );
    accept(&peer, &directive("Click Green instead")?).await?;
    incoming(
        &peer,
        json!({"type":"computer.commands","updates":[
            {"op":"delta","command_id":"streamed","field":"text","append":"obsolete"},
            {"op":"ready","command_id":"streamed","command":{"type":"computer.text","text":"obsolete"}},
            {"op":"begin","command_id":"new","command_type":"computer.click"},
            {"op":"ready","command_id":"new","command":{"type":"computer.click","x":310,"y":360}}
        ]}),
    )
    .await?;
    peer.incoming.send(json!({"kind":"dc_closed"})).await?;
    receive.await?;
    session.commands(&mut backend, rx, false).await?;
    let stale = next_event(&mut peer).await?;
    assert_eq!(stale["results"][0]["status"], "failed");
    assert_eq!(stale["results"][1]["status"], "succeeded");
    let current = next_event(&mut peer).await?;
    assert_eq!(current["results"][0]["status"], "failed");
    assert_eq!(current["results"][1]["status"], "succeeded");
    assert_eq!(backend.step, 2);
    Ok(())
}

#[tokio::test]
async fn only_a_human_can_answer_a_confirmation_and_denial_retires_the_goal() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--bar",
        "--prompt",
        "Open the list",
    ]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 0).await?;
    let (observer, mut log) = mpsc::unbounded_channel();
    let session = session.with_observer(observer);
    let (tx, control) = mpsc::channel(8);
    let drive = async {
        incoming(&peer, json!({"type":"session.created"})).await?;
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        answer
            .send(response("set_directive", "", "Click Green"))
            .unwrap();
        let event = next_event(&mut peer).await?;
        accept(&peer, &event).await?;
        let (_, _, pending) = next_review(&mut peer, &mut requests).await?;
        incoming(&peer, json!({"type":"computer.commands","updates":[
            {"op":"ready","command_id":"confirm","command":{"type":"computer.confirm","title":"Open the list?"}},
            {"op":"ready","command_id":"click","command":{"type":"computer.click","x":310,"y":360}}
        ]})).await?;
        loop {
            if let SessionEvent::ConfirmPrompt(Some(request)) = log.recv().await.unwrap() {
                assert_eq!(request.command_id, "confirm");
                break;
            }
        }
        let _ = pending.send(response("message_skydive", "", "Go ahead"));
        tx.send(ControlCommand::ConfirmResponse {
            command_id: "confirm".into(),
            approved: false,
        })
        .await?;
        let ack = next_event(&mut peer).await?;
        assert_eq!(ack["type"], "computer.command.results");
        assert_eq!(ack["results"][0]["status"], "failed");
        assert_eq!(ack["results"][1]["status"], "failed");
        tx.send(ControlCommand::SubmitText("/planner status".into()))
            .await?;
        notice(&mut log, "Waiting for a typed goal").await;
        tx.send(ControlCommand::Disconnect).await?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(
            session.run_with_control(&mut backend, events, Some(control)),
            drive
        )
    })
    .await??;
    assert_eq!(backend.step, 1);
    Ok(())
}

#[tokio::test]
async fn chrome_bar_planner_writes_trace_without_ui_only_websocket_packets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let trace_path = dir.path().join("planner-trace.jsonl");
    let opts = Options::parse_from(["freefall", "--bar", "--transport", "chrome", "--planner"]);
    let trace = Trace::open(Some(&trace_path))?;
    let backend = Backend::open(&opts).await?;
    let (obs_tx, mut obs_rx) = mpsc::unbounded_channel();
    let (session, _, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let session = session.with_observer(obs_tx);

    session.submit_text("/planner status").await?;
    session
        .update_planner_review(ReviewChange::IntervalSeconds(45))
        .await?;

    // No UI-only log/planner/planner_setting packets should be queued for headless Chromium.
    assert!(peer.outgoing.try_recv().is_err());

    let mut saw_log = false;
    let mut saw_notice = false;
    let mut saw_review = false;
    while let Ok(ev) = obs_rx.try_recv() {
        match ev {
            SessionEvent::Log(line) if line.starts_with("[PLANNER]") => saw_log = true,
            SessionEvent::Planner(_) => saw_notice = true,
            SessionEvent::PlannerReview(ReviewChange::IntervalSeconds(45)) => saw_review = true,
            _ => {}
        }
    }
    assert!(saw_log && saw_notice && saw_review);

    let trace_text = std::fs::read_to_string(&trace_path)?;
    assert!(
        trace_text.contains("[PLANNER]"),
        "expected [PLANNER] entries in trace under --bar --transport chrome: {trace_text}"
    );
    Ok(())
}

#[tokio::test]
async fn planner_routes_text1_ink_replies_without_drawing_on_overlay() -> Result<()> {
    use crate::renderer::{Applied, Renderer, Request};

    let opts = Options::parse_from(["freefall", "--planner", "--prompt", "Report progress"]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (renderer, mut draw_requests) = Renderer::channel();
    backend.renderer = Some(renderer);
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 0).await?;
    let (observer, mut log) = mpsc::unbounded_channel();
    let session = session.with_observer(observer);
    let drive = async {
        incoming(&peer, json!({"type":"session.created"})).await?;
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        answer
            .send(response("set_directive", "", "Report status"))
            .unwrap();
        let event = next_event(&mut peer).await?;
        accept(&peer, &event).await?;
        let _ = next_activity(&mut log).await;

        let (_, _, hold_review) = next_review(&mut peer, &mut requests).await?;
        incoming(
            &peer,
            json!({"type":"computer.commands","updates":[
                {"op":"ready","command_id":"r1","command":{"type":"computer.ink","tool":"text1","text":"[To Planner] Two rows ready","points":[[10,10]]}},
                {"op":"ready","command_id":"r2","command":{"type":"computer.ink","tool":"text1","text":"Checking the next row","points":[[20,20]]}},
                {"op":"ready","command_id":"l1","command":{"type":"computer.ink","tool":"text1","text":"@label Total","points":[[30,30]]}},
                {"op":"ready","command_id":"p1","command":{"type":"computer.ink","tool":"pen","points":[[10,10],[50,50]]}}
            ]}),
        )
        .await?;

        // Only the explicit @label callout and pen stroke should hit the desktop overlay.
        let Request::Apply(first_draw, reply) =
            timeout(Duration::from_secs(2), draw_requests.recv())
                .await?
                .unwrap()
        else {
            panic!("expected Apply for @label");
        };
        assert_eq!(first_draw["text"], "@label Total");
        reply.send(Ok(Applied::default())).unwrap();

        let Request::Apply(second_draw, reply) =
            timeout(Duration::from_secs(2), draw_requests.recv())
                .await?
                .unwrap()
        else {
            panic!("expected Apply for pen");
        };
        assert_eq!(second_draw["tool"], "pen");
        reply.send(Ok(Applied::default())).unwrap();

        let ack = next_event(&mut peer).await?;
        assert_eq!(ack["type"], "computer.command.results");
        let results = ack["results"].as_array().unwrap();
        assert_eq!(results.len(), 4);
        assert!(results.iter().all(|r| r["status"] == "succeeded"));
        assert!(draw_requests.try_recv().is_err());

        hold_review
            .send(response("wait_for_update", "Got it", ""))
            .unwrap();
        let (context, _, done) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(
            ageless(&context["task"]["progress"]["reports"]),
            json!([{"directive_number": 1, "queue_number": 0, "text": "Two rows ready"}])
        );
        assert_eq!(
            context["task"]["progress"]["observations"],
            json!([
                {"reply": "Checking the next row"},
                {"reply": "@label Total"}
            ])
        );
        done.send(response("finish_task", "Done", "Done")).unwrap();
        let _ = next_event(&mut peer).await?;
        peer.incoming.send(json!({"kind":"dc_closed"})).await?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(session.run(&mut backend, events), drive)
    })
    .await??;

    // Also verify [To Planner] text1 replies succeed when no overlay renderer exists (--no-overlay).
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--no-overlay",
        "--prompt",
        "Report without overlay",
    ]);
    let mut backend = Backend::open(&opts).await?;
    backend.renderer = None;
    backend.screen.ink = false;
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 0).await?;
    let drive_no_overlay = async {
        incoming(&peer, json!({"type":"session.created"})).await?;
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        answer
            .send(response("set_directive", "", "Report headless"))
            .unwrap();
        let event = next_event(&mut peer).await?;
        accept(&peer, &event).await?;
        let (_, _, hold_review) = next_review(&mut peer, &mut requests).await?;
        incoming(
            &peer,
            json!({"type":"computer.commands","updates":[
                {"op":"ready","command_id":"h1","command":{"type":"computer.ink","tool":"text1","text":"[To Planner] Works without overlay"}}
            ]}),
        )
        .await?;
        let ack = next_event(&mut peer).await?;
        assert_eq!(ack["results"][0]["status"], "succeeded");
        hold_review
            .send(response("wait_for_update", "Headless ok", ""))
            .unwrap();
        let (context, _, done) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(
            ageless(&context["task"]["progress"]["reports"]),
            json!([{"directive_number": 1, "queue_number": 0, "text": "Works without overlay"}])
        );
        done.send(response("finish_task", "Done", "Done")).unwrap();
        let _ = next_event(&mut peer).await?;
        peer.incoming.send(json!({"kind":"dc_closed"})).await?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(session.run(&mut backend, events), drive_no_overlay)
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn continuous_mode_keeps_active_plan_across_transient_review_failures() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--planner-mode",
        "continuous",
        "--prompt",
        "Keep working continuously",
    ]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 1).await?;
    let (observer, mut log) = tokio::sync::mpsc::unbounded_channel();
    let drive = async {
        incoming(&peer, json!({"type":"session.created"})).await?;
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        answer
            .send(tool_response(
                "set_plan",
                json!({"memory":"Active","text":"Work continuously","queue":["Step one","Step two"]}),
            ))
            .unwrap();
        let first = next_event(&mut peer).await?;
        accept(&peer, &first).await?;

        // Two transient review failures must keep the active plan running without sending Hold.
        for attempt in ["(1/3)", "(2/3)"] {
            let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
            answer.send(priorities(&[&"x".repeat(241)])).unwrap();
            loop {
                if matches!(log.recv().await.unwrap(), SessionEvent::Log(line) if line.contains("Keeping current plan") && line.contains(attempt))
                {
                    break;
                }
            }
            incoming(
                &peer,
                json!({"type":"computer.commands","updates":[
                    {"op":"ready","command_id":format!("ok_{attempt}"),"command":{"type":"computer.click","x":310,"y":360}}
                ]}),
            )
            .await?;
            let result = next_event(&mut peer).await?;
            assert_eq!(result["type"], "computer.command.results");
            assert_eq!(result["results"][0]["status"], "succeeded");
        }

        // A valid review resets the consecutive failure counter.
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        answer.send(priorities(&["Step three"])).unwrap();
        let updated = next_event(&mut peer).await?;
        assert!(updated["text"].as_str().unwrap().contains("Step three"));
        accept(&peer, &updated).await?;

        // Three consecutive failures in a row should pause and send Hold.
        for _ in 0..3 {
            let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
            answer
                .send("data: {\"type\":\"response.failed\"}\n\n".into())
                .unwrap();
        }
        assert_eq!(next_event(&mut peer).await?["text"], HOLD);
        notice(&mut log, "Review failed").await;
        peer.incoming.send(json!({"kind":"dc_closed"})).await?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(
            session.with_observer(observer).run(&mut backend, events),
            drive
        )
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn only_a_late_blocker_discards_finished_orders() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--planner-mode",
        "continuous",
        "--prompt",
        "Triage tickets",
    ]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 0).await?;
    let drive = async {
        incoming(&peer, json!({"type":"session.created"})).await?;
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        answer
            .send(tool_response(
                "set_plan",
                json!({
                    "memory": "Billing first",
                    "text": "Tag open tickets.",
                    "queue": ["Tag billing tickets", "Assign owners"]
                }),
            ))
            .unwrap();
        let first = next_event(&mut peer).await?;
        accept(&peer, &first).await?;

        // Progress and alerts during inference must not discard update_queue,
        // and empty memory must preserve prior memory.
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        incoming(
            &peer,
            json!({"type":"computer.label.updated","title":"[To Planner] Tags confirmed, new outage tickets arriving"}),
        )
        .await?;
        tokio::task::yield_now().await;
        answer
            .send(tool_response(
                "update_queue",
                json!({"memory": "", "queue": ["Tag outage tickets", "Assign owners"]}),
            ))
            .unwrap();
        let dispatched = next_event(&mut peer).await?;
        assert!(
            dispatched["text"]
                .as_str()
                .unwrap()
                .contains("Tag outage tickets")
        );
        accept(&peer, &dispatched).await?;

        // Next review must still see the unconsumed report and preserved memory.
        let (ctx, _, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(ctx["task"]["memory"], "Billing first");
        assert_eq!(ctx["task"]["progress"]["new_reports"], 1);

        // A blocker during inference discards orders that did not take it into account.
        incoming(
            &peer,
            json!({"type":"computer.label.updated","title":"[To Planner] Assignment is blocked"}),
        )
        .await?;
        tokio::task::yield_now().await;
        answer
            .send(tool_response(
                "update_queue",
                json!({"memory": "Stale", "queue": ["Assign the next ticket"]}),
            ))
            .unwrap();
        let (recheck_ctx, _, answer) = next_review(&mut peer, &mut requests).await?;
        assert_eq!(recheck_ctx["task"]["memory"], "Billing first");
        assert!(
            recheck_ctx["task"]["progress"]["new_reports"]
                .as_u64()
                .unwrap()
                >= 1
        );
        answer
            .send(tool_response(
                "update_queue",
                json!({"memory": "No access", "queue": ["Skip assignment and keep tagging"]}),
            ))
            .unwrap();
        let revised = next_event(&mut peer).await?;
        assert!(
            revised["text"]
                .as_str()
                .unwrap()
                .contains("Skip assignment")
        );
        accept(&peer, &revised).await?;

        peer.incoming.send(json!({"kind":"dc_closed"})).await?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(session.run(&mut backend, events), drive)
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn going_quiet_resends_the_routine_without_a_review() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--planner-mode",
        "continuous",
        "--planner-nudge",
        "1",
        "--prompt",
        "Watch the list",
    ]);
    let trace = Trace::default();
    let mut backend = Backend::open(&opts).await?;
    let (mut session, events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let mut requests = fake_model(&mut session, 3600).await?;
    let drive = async {
        incoming(&peer, json!({"type":"session.created"})).await?;
        let (_, _, answer) = next_review(&mut peer, &mut requests).await?;
        answer
            .send(tool_response(
                "set_plan",
                json!({
                    "memory":"", "text":"Read only", "queue":["Open the list"],
                    "routine":["Clear finished rows", "Check for new rows"]
                }),
            ))
            .unwrap();
        let orders = next_event(&mut peer).await?;
        let orders_text = orders["text"].as_str().unwrap();
        assert!(orders_text.contains("Queue: 1. Open the list Routine"));
        assert!(orders_text.ends_with("1. Clear finished rows 2. Check for new rows"));
        accept(&peer, &orders).await?;

        let nudge = next_event(&mut peer).await?;
        let text = nudge["text"].as_str().unwrap();
        assert!(
            text.starts_with("[Planner] Directive: Read only You stopped acting."),
            "{text}"
        );
        assert!(!text.contains("Open the list"), "{text}");
        assert!(text.ends_with("1. Clear finished rows 2. Check for new rows"));
        accept(&peer, &nudge).await?;
        assert!(requests.try_recv().is_err());

        // The reminder must not disturb the directive that owns the input gate.
        incoming(
            &peer,
            json!({"type":"computer.commands","updates":[
                {"op":"ready","command_id":"resumed","command":{"type":"computer.click","x":320,"y":340}}
            ]}),
        )
        .await?;
        let result = next_event(&mut peer).await?;
        assert_eq!(result["results"][0]["status"], "succeeded");
        peer.incoming.send(json!({"kind":"dc_closed"})).await
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(session.run(&mut backend, events), drive)
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn reminders_need_repeatable_work_and_an_active_directive() -> Result<()> {
    let opts = Options::parse_from([
        "freefall",
        "--planner",
        "--planner-mode",
        "continuous",
        "--prompt",
        "Test",
    ]);
    let trace = Trace::default();
    let backend = Backend::open(&opts).await?;
    let (session, _events, mut peer) = session::pair(&opts, &trace, &backend.capture);
    let planner = session.planner.as_ref().unwrap();
    let send = |name: &str, args: Value| -> Result<Option<Value>> {
        let call = codex::decode(tool_response(name, args).as_bytes())?;
        Ok(planner.apply(call, 0, 0)?.event)
    };
    let receive = |event: Value| planner.accepted(event["event_id"].as_str().unwrap());
    let nudge = || {
        let mut state = planner.state.lock().unwrap();
        let task = state.task.as_mut().unwrap();
        task.progress.quiet_for(Duration::from_secs(5));
        state.nudge().map(|(text, _)| text)
    };

    let plan = json!({"memory":"", "text":"Inspect", "queue":["Read A"], "routine":[]});
    assert!(receive(send("set_plan", plan)?.unwrap()));
    assert_eq!(nudge(), None);

    let update = json!({"memory":"", "queue":["Read A"], "routine":["Refresh"]});
    let event = send("update_queue", update)?.expect("A new routine is not a duplicate");
    assert_eq!(nudge(), None, "Orders in transit are not a stall");
    assert!(receive(event));
    assert!(nudge().unwrap().ends_with("1. Refresh"));

    // Omitting the routine keeps it.
    let update = json!({"memory":"", "queue":["Read B"], "routine":[]});
    assert!(receive(send("update_queue", update)?.unwrap()));
    assert!(nudge().unwrap().ends_with("1. Refresh"));

    // Skydive cannot resume while the user has desktop actions paused.
    session.freshness.record_delivery(0);
    for paused in [true, false] {
        session.actions.send_modify(|a| {
            a.set_paused(paused);
        });
        {
            let mut state = planner.state.lock().unwrap();
            let task = state.task.as_mut().unwrap();
            task.progress.quiet_for(Duration::from_secs(60));
        }
        let _ = timeout(QUIET_TICK / 2, planner.keep_moving(&session)).await;
        assert_eq!(peer.outgoing.try_recv().is_err(), paused);
    }

    planner.state.lock().unwrap().config.nudge_seconds = 0;
    assert_eq!(nudge(), None);
    planner.state.lock().unwrap().config.nudge_seconds = 2;
    planner.confirmation_started();
    assert_eq!(nudge(), None);
    planner.confirmation_finished(true);
    assert!(planner.revise(|s| s.paused = true));
    assert_eq!(nudge(), None);
    assert!(
        send(
            "message_skydive",
            json!({"memory":"", "text":"Hi", "routine":["x"]})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn work_drying_up_brings_the_next_review_forward() {
    let last = Instant::now() - Duration::from_secs(10);
    let mut state = State {
        config: PlannerConfig {
            mode: PlannerMode::Continuous,
            interval_seconds: 60,
            ..Default::default()
        },
        task: Some(Task::default()),
        ..Default::default()
    };
    let routine = last + Duration::from_secs(60);
    assert_eq!(state.review_at(last), routine);
    let progress = &mut state.task.as_mut().unwrap().progress;
    progress.quiet_for(Duration::from_secs(4));
    let quiet = progress.quiet_from().unwrap();
    assert_eq!(state.review_at(last), quiet + Duration::from_secs(2));
    // The parent has already looked since the work stopped.
    let seen = Instant::now();
    assert_eq!(state.review_at(seen), seen + Duration::from_secs(60));
    // Never more often than the shortest interval.
    let recent = Instant::now() - Duration::from_millis(4500);
    assert_eq!(state.review_at(recent), recent + Duration::from_secs(5));
    state.config.mode = PlannerMode::Step;
    assert_eq!(state.review_at(last), routine);
}

/// Ages depend on scheduling, so exact comparisons leave them out.
fn ageless(value: &Value) -> Value {
    let mut value = value.clone();
    let strip = |v: &mut Value| {
        let age = v.as_object_mut().unwrap().remove("age_seconds");
        assert!(age.is_some_and(|age| age.is_u64()));
    };
    match &mut value {
        Value::Array(items) => items.iter_mut().for_each(strip),
        item => strip(item),
    }
    value
}
