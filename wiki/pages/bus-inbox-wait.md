# What will bite you about waiting on a bus inbox?

PAN-583 replaced the autonomous task's poll-and-yield inbox loop with a wait:
`DurableInbox::recv` (`pancetta/src/message_bus.rs:1691`) returns the next
message or waits on the channel's wake signal, a `tokio::sync::Notify` kept
in `ChannelTx::wake` (`pancetta/src/message_bus.rs:1398`). The old loop kept
the task always runnable, so an idle station burned one to two cores. Five
things are easy to get wrong when you touch it.

## A raw `Sender` raises no wake

Only the bus raises the wake: `count_enqueued` after every enqueue
(`pancetta/src/message_bus.rs:2243`), and after every durable park in
`send_message_durable` (`pancetta/src/message_bus.rs:2062`) and
`park_for_test` (`pancetta/src/message_bus.rs:2369`). A message pushed
through the raw `Sender` that `create_channel` or `get_or_create_channel`
returns is seen only on the next `recv` call. Production code sends to a
waiting consumer through `MessageBus` methods; a test that uses a raw sender
must not expect it to end a wait.

## Handle in the `select!` arm body

`recv` is cancel-safe: only its synchronous `try_recv` takes a message. Work
done inside a future that `select!` can drop is not. Before PAN-583 the
handlers ran inside the polled future, so a slot poll that won the race while
a watchlist edit waited for the operator lock dropped the edit. Keep the
handler in the arm body (`message = auto_inbox.recv() => { … }`,
`pancetta/src/coordinator/autonomous.rs:3447`), which `select!` never
cancels, and drain what is already queued with `try_recv`
(`pancetta/src/coordinator/autonomous.rs:3630`).

## A stored permit causes one spurious wake

`notify_one` with nobody waiting stores one permit, so the next `notified()`
completes at once. If the message it announced was already drained, `recv`
finds the inbox empty and waits again. That costs one extra loop, never a
lost or duplicated message.

## The rig route notifies too (I10)

`send_rig_command_if`, the lock-free key-down path, reaches `count_enqueued`,
so every key-down now calls `notify_one` on Hamlib's channel. Nothing waits
on Hamlib's wake (the Hamlib loop reads with `try_recv` and a 10 ms sleep),
so the call is one compare-exchange with no lock and no await. A future
Hamlib consumer that waits on `recv` must re-check I10, because `notify_one`
takes the waiter lock when a task is waiting.

## Paused tokio time does not move the `SlotClock`

With the spin gone the runtime can go idle, but the autonomous slot timer
reads the coordinator's wall-clock `SlotClock` (I43, `SlotClock::system`,
`pancetta-core/src/slot_clock.rs:191`), not tokio time. Real-task tests
that need a slot boundary still wait for a real one;
`tokio::time::advance` does not reach it.
