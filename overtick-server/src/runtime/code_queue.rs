//! A player's code changes run one at a time in the order they joined, however long each takes to
//! compile, so the last one stays.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Condvar, Mutex},
};

use overtick_types::UserId;

use super::ServerError;

/// The one that runs is among them.
const MAX_QUEUED: usize = 4;

#[derive(Debug, Default)]
pub(super) struct CodeQueues {
    tickets: Mutex<BTreeMap<UserId, VecDeque<u64>>>,
    left: Condvar,
}

/// A place in the queue, given up when dropped.
#[derive(Debug)]
pub struct CodeTurn {
    queues: Arc<CodeQueues>,
    pub(crate) user: UserId,
    ticket: u64,
}

impl CodeQueues {
    pub(super) fn join(self: &Arc<Self>, user: UserId) -> Result<CodeTurn, ServerError> {
        let mut tickets = self.tickets.lock().map_err(|_| ServerError::LockPoisoned)?;
        let queue = tickets.entry(user).or_default();
        if queue.len() >= MAX_QUEUED {
            return Err(ServerError::Rejected("too many code changes at once"));
        }
        let ticket = queue.back().map_or(0, |last| last + 1);
        queue.push_back(ticket);
        Ok(CodeTurn { queues: Arc::clone(self), user, ticket })
    }
}

impl CodeTurn {
    pub(crate) fn wait(&self) -> Result<(), ServerError> {
        let mut tickets = self.queues.tickets.lock().map_err(|_| ServerError::LockPoisoned)?;
        while tickets.get(&self.user).and_then(VecDeque::front) != Some(&self.ticket) {
            tickets = self.queues.left.wait(tickets).map_err(|_| ServerError::LockPoisoned)?;
        }
        Ok(())
    }
}

impl Drop for CodeTurn {
    fn drop(&mut self) {
        if let Ok(mut tickets) = self.queues.tickets.lock()
            && let Some(queue) = tickets.get_mut(&self.user)
        {
            queue.retain(|&ticket| ticket != self.ticket);
            if queue.is_empty() {
                tickets.remove(&self.user);
            }
        }
        self.queues.left.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn turns_come_in_the_order_of_joining() {
        let queues = Arc::new(CodeQueues::default());
        let user = UserId(1);
        let order = Mutex::new(Vec::new());
        let turns: Vec<_> = (0..MAX_QUEUED).map(|_| queues.join(user).unwrap()).collect();
        assert!(queues.join(user).is_err());
        queues.join(UserId(2)).unwrap().wait().unwrap();
        thread::scope(|s| {
            for (i, turn) in turns.into_iter().enumerate().rev() {
                let order = &order;
                s.spawn(move || {
                    // The third one gives up without ever waiting.
                    if i != 2 {
                        turn.wait().unwrap();
                        order.lock().unwrap().push(i);
                    }
                });
            }
        });
        assert_eq!(*order.lock().unwrap(), [0, 1, 3]);
        assert!(queues.tickets.lock().unwrap().is_empty());
    }
}
