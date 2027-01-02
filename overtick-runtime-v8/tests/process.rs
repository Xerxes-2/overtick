#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::{
    fs,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use overtick_engine::{RoomState, World, WorldSnapshot};
use overtick_runtime_v8::{
    ForeignSegment, JsModule, V8BotInstance, V8SandboxConfig, V8TickOutcome, V8TickResult,
    WorkerCommand, serve_bot,
};
use overtick_types::{BodyPartType, Creep, ObjId, Pos, RoomName, Terrain, UserId};

const USER: UserId = UserId(1);

/// Not a test: the other tests start this binary again to be the process of a bot.
#[test]
#[ignore = "waits for a server on its standard input"]
fn worker() {
    serve_bot().unwrap();
}

fn command() -> WorkerCommand {
    WorkerCommand {
        program: std::env::current_exe().unwrap(),
        args: ["--exact", "worker", "--ignored"].map(str::to_owned).to_vec(),
    }
}

fn bot(main: &str, config: V8SandboxConfig, command: Option<WorkerCommand>) -> V8BotInstance {
    let modules = [("main".to_owned(), JsModule::Text(main.to_owned()))].into();
    V8BotInstance::launch(&modules, config, command).unwrap()
}

fn world() -> World {
    let mut world = World::new(100);
    world.register_user(USER, "alice");
    let room: RoomName = "W1N1".parse().unwrap();
    let mut state = RoomState::empty(room, Terrain::plain());
    let at = Pos::new(25, 25).unwrap();
    state.creeps.push(Creep::new(ObjId::from_u64(7), "walker", USER, at, &[BodyPartType::Move]));
    world.insert_room(state);
    world
}

/// All of a result but its CPU time and process.
fn text_of(result: V8TickResult) -> String {
    format!(
        "{:?}",
        V8TickResult {
            cpu_used: 0.0,
            compute_ms: 0.0,
            cpu_bucket: 0.0,
            unbilled: Duration::ZERO,
            process: None,
            ..result
        }
    )
}

/// The bot started with `marker`, among the processes that this one started: tests send it signals.
fn process_of(marker: &str) -> u32 {
    let own = format!("PPid:\t{}\n", std::process::id());
    let is_bot = |pid: &u32| {
        let is_child =
            fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|s| s.contains(&own));
        let line = fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        is_child && line.split('\0').any(|argument| argument == marker)
    };
    let names =
        fs::read_dir("/proc").unwrap().filter_map(|e| e.ok()?.file_name().into_string().ok());
    let mut bots = names.filter_map(|name| name.parse().ok()).filter(is_bot);
    let bot = bots.next().unwrap();
    assert_eq!(bots.next(), None);
    bot
}

/// `marker` runs no test: it only tells this bot from those of the other tests.
fn marked_command(marker: &str) -> WorkerCommand {
    let mut command = command();
    command.args.extend(["--skip".to_owned(), marker.to_owned()]);
    command
}

fn signal(pid: u32, name: &str) {
    assert!(Command::new("kill").args([name, &pid.to_string()]).status().unwrap().success());
}

fn all_threads(pid: u32) -> Vec<String> {
    let threads = fs::read_dir(format!("/proc/{pid}/task")).unwrap();
    threads.map(|t| fs::read_to_string(t.unwrap().path().join("status")).unwrap()).collect()
}

const BUSY_BOT: &str = r#"
    global.age = 0;
    module.exports.loop = function() {
      const seen = [Memory.ticks, RawMemory.segments[3], InterShardMemory.getLocal()];
      console.log(Game.time, ++global.age, JSON.stringify(seen), Game.cpu.bucket > 9000);
      console.log(require.timestamp, JSON.stringify(RawMemory.foreignSegment));
      console.logUnsafe(Object.getOwnPropertyNames(globalThis).length);
      Memory.ticks = (Memory.ticks || 0) + 1;
      RawMemory.setActiveSegments([3]);
      RawMemory.segments[3] = '能量' + Game.time;
      RawMemory.setPublicSegments([3]);
      RawMemory.setDefaultPublicSegment(3);
      RawMemory.setActiveForeignSegment('bob', 5);
      InterShardMemory.setLocal('at ' + Game.time);
      const creep = Game.creeps.walker;
      console.log(creep.move(TOP), creep.say('hi'), creep.moveTo(3, 4), new Room.Terrain('W1N1').get(1, 1));
      Game.rooms.W1N1.createFlag(4, 5, 'flag' + Game.time);
      Game.rooms.W1N1.visual.circle(1, 2);
      new RoomVisual().circle(3, 4);
      Game.map.visual.text('x', creep.pos);
      Game.market.createOrder({ type: ORDER_BUY, resourceType: 'pixel', price: 1, totalAmount: 1 });
      if (Game.time === 102) throw new Error('at 102');
      if (Game.time === 103) Game.cpu.halt();
    };
"#;

#[test]
fn a_bot_does_the_same_in_its_own_process() {
    let mut world = world();
    let config =
        V8SandboxConfig { code_timestamp: 1_767_225_600_000, ..V8SandboxConfig::default() };
    let mut here = bot(BUSY_BOT, config, None);
    let mut apart = bot(BUSY_BOT, config, Some(command()));
    let terrains = std::sync::Arc::new(WorldSnapshot::for_user(&world, USER).all_terrains());
    let mut memory = Vec::new();
    for time in 100..106 {
        world.time = time;
        let run = |bot: &mut V8BotInstance| {
            let snapshot = WorldSnapshot::for_user(&world, USER).to_tick_snapshot();
            let console = [format!("'typed ' + ({time} + 1)"), "nope()".to_owned()];
            let terrains = Arc::clone(&terrains);
            let data = (time > 100).then(|| "news".to_owned());
            let foreign = Some(ForeignSegment { username: "bob".to_owned(), id: 5, data });
            bot.run_owned_snapshot_full(snapshot, terrains, memory.clone(), &console, foreign)
                .unwrap()
        };
        let expected = run(&mut here);
        assert_eq!(text_of(run(&mut apart)), text_of(expected.clone()), "tick {time}");
        let data = if time > 100 { r#","data":"news""# } else { "" };
        let seen = format!(r#"1767225600000 {{"username":"bob","id":5{data}}}"#);
        assert!(expected.output.logs.contains(&seen), "{:?}", expected.output.logs);
        memory = expected.output.raw_memory.unwrap_or(memory);
    }
}

#[test]
fn garbage_of_a_tick_is_gone_in_the_next() {
    let main =
        "module.exports.loop = () => { console.log(Game.cpu.getHeapStatistics().used_heap_size);
        for (let i = 0; i < 100; i++) Array.from({ length: 1000 }, (_, k) => k + 0.5); };";
    let world = world();
    let mut bot = bot(main, V8SandboxConfig::default(), Some(command()));
    let used = [(); 8].map(|()| {
        let logs = bot.run_tick(&world, USER).unwrap().output.logs;
        logs[0].parse::<f64>().unwrap()
    });
    assert!(used.iter().all(|&later| later < used[0] + 1e6), "{used:?}");
}

/// V8 then frees a part of its table of functions, with a system call that only some builds make.
#[test]
fn a_bot_outlives_its_functions() {
    let main = "global.ticks = 0; module.exports.loop = () => { ticks++;
        eval(`[${`() => ${ticks},`.repeat(20000)}]`).forEach((f) => f());
        for (let i = 0; i < 40; i++) new Array(1e5).fill(i + 0.5);
        console.log(ticks); };";
    let world = world();
    let mut bot = bot(main, V8SandboxConfig::default(), Some(command()));
    for tick in 1..=30 {
        let result = bot.run_tick(&world, USER).unwrap();
        assert_eq!(result.output.logs, [tick.to_string()], "{:?}", result.outcome);
    }
}

#[test]
fn game_and_memory_of_a_tick_are_gone_in_the_next() {
    let world = world();
    let pin = "Object.defineProperty(global, 'Memory', { configurable: true, value: big })";
    for hold in ["Game.big = big", "Memory.big = big", pin] {
        let main = format!(
            "module.exports.loop = () => {{
            console.log(Game.cpu.getHeapStatistics().used_heap_size);
            const big = Array.from({{ length: 50000 }}, (_, i) => ({{ i }})); {hold}; }};"
        );
        let mut bot = bot(&main, V8SandboxConfig::default(), Some(command()));
        let used = [(); 8].map(|()| {
            let logs = bot.run_tick(&world, USER).unwrap().output.logs;
            logs[0].parse::<f64>().unwrap()
        });
        assert!(used.iter().all(|&later| later < used[0] + 1e6), "{hold}: {used:?}");
    }
}

#[test]
fn a_heap_that_fills_up_between_ticks_keeps_its_limit() {
    let main = "global.kept = []; module.exports.loop = () => {
        for (let i = 0; i < 10000; i++) kept.push({ i, at: [Game.time, i] });
        console.log(Game.cpu.getHeapStatistics().heap_size_limit); };";
    let (world, mut bot) = (world(), bot(main, V8SandboxConfig::default(), Some(command())));
    for tick in 0.. {
        let result = bot.run_tick(&world, USER).unwrap();
        if let V8TickOutcome::Exception(error) = result.outcome {
            assert!(tick > 100 && error.contains("memory limit"), "{tick}: {error}");
            break;
        }
        assert_eq!(result.output.logs, ["268435456"], "{tick}");
    }
}

#[test]
fn every_thread_of_a_bot_is_locked() {
    let _bot = bot(BUSY_BOT, V8SandboxConfig::default(), Some(marked_command("bare")));
    let pid = process_of("bare");
    assert_eq!(fs::read(format!("/proc/{pid}/environ")).unwrap(), b"");
    for status in all_threads(pid) {
        assert!(status.contains("\nSeccomp:\t2\n"), "{status}");
    }
}

#[test]
fn a_bot_whose_process_dies_loses_a_tick_and_its_global() {
    let mut world = world();
    let mut bot = bot(BUSY_BOT, V8SandboxConfig::default(), Some(marked_command("dies")));
    assert_eq!(bot.run_tick(&world, USER).unwrap().outcome, V8TickOutcome::Ok);
    signal(process_of("dies"), "-KILL");
    world.time = 101;
    let died = bot.run_tick(&world, USER).unwrap();
    let V8TickOutcome::Exception(error) = died.outcome else { panic!("{:?}", died.outcome) };
    assert!(error.contains("signal: 9"), "{error}");
    assert!((died.cpu_bucket - 9520.0).abs() < 1.0, "{}", died.cpu_bucket);
    world.time = 104;
    let next = bot.run_tick(&world, USER).unwrap();
    assert_eq!(next.outcome, V8TickOutcome::Ok);
    assert_eq!(next.output.logs[0], r#"104 1 [null,"能量100","at 100"] true"#);
}

#[test]
fn a_process_that_hangs_is_replaced() {
    let mut world = world();
    let config = V8SandboxConfig { timeout_ms: 50, ..V8SandboxConfig::default() };
    let mut bot = bot(BUSY_BOT, config, Some(marked_command("hangs")));
    let hung = process_of("hangs");
    signal(hung, "-STOP");
    // One thread takes the signal, and the others run on until it does.
    while !all_threads(hung).iter().all(|status| status.contains("\nState:\tT")) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let start = Instant::now();
    let result = bot.run_tick(&world, USER).unwrap();
    assert!(!result.unbilled.is_zero());
    assert!(result.compute_ms > 0.0 && result.compute_ms == result.cpu_used);
    let outcome = result.outcome;
    let V8TickOutcome::Exception(error) = outcome else { panic!("{outcome:?}") };
    assert!(error.contains("did not answer in time"), "{error}");
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(!fs::exists(format!("/proc/{hung}")).unwrap());
    world.time = 101;
    assert_eq!(bot.run_tick(&world, USER).unwrap().outcome, V8TickOutcome::Ok);
}

/// In a process of its own, so that this fails instead of never ending.
#[test]
fn a_loop_around_an_unrolled_loop_can_be_stopped() {
    let main = "module.exports.loop = () => { for (;;) new Array(1000).fill(1.5); };";
    let config = V8SandboxConfig { timeout_ms: 2000, ..V8SandboxConfig::default() };
    let mut bot = bot(main, config, Some(command()));
    assert_eq!(bot.run_tick(&world(), USER).unwrap().outcome, V8TickOutcome::TimedOut);
}

#[test]
fn visuals_over_the_limit_are_dropped_alone() {
    let draw = "module.exports.loop = () => { Memory.a = 1; const text = 'x'.repeat(400000);
        for (let x = 0; x < 100; x++) new RoomVisual('W' + x + 'N1').text(text, 1, 1); };";
    let mut bot = bot(draw, V8SandboxConfig::default(), Some(command()));
    let result = bot.run_tick(&world(), USER).unwrap();
    assert_eq!(result.outcome, V8TickOutcome::Ok);
    assert_eq!(result.output.visuals.len(), (16 << 20) / 400_100);
    assert_eq!(result.output.raw_memory.unwrap(), br#"{"a":1}"#);
}

#[test]
fn a_bot_outlasts_the_signals_that_stop_the_server() {
    let world = world();
    let mut bot = bot(BUSY_BOT, V8SandboxConfig::default(), Some(marked_command("signals")));
    for name in ["-INT", "-TERM"] {
        signal(process_of("signals"), name);
    }
    assert_eq!(bot.run_tick(&world, USER).unwrap().outcome, V8TickOutcome::Ok);
}

#[test]
fn a_program_that_is_no_bot_is_an_error() {
    let modules = [("main".to_owned(), JsModule::Text(String::new()))].into();
    for program in ["true", "/nonexistent"] {
        let command = WorkerCommand { program: program.into(), args: Vec::new() };
        let started = V8BotInstance::launch(&modules, V8SandboxConfig::default(), Some(command));
        assert!(started.is_err(), "{program}");
    }
}
