//! What plays next: the opened list, what the user queued, shuffle and repeat.

use std::collections::VecDeque;

use rand::seq::SliceRandom;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

impl Repeat {
    /// The next one when the user presses the button.
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Queue<T> {
    /// The opened list, in its own order.
    items: Vec<T>,
    /// Indices of `items` in the order they play.
    order: Vec<usize>,
    /// Position in `order`.
    position: usize,
    /// Added by the user; these play before the rest of the list.
    queued: VecDeque<T>,
    /// The current item came from `queued`, not from `items`.
    playing_queued: Option<T>,
    shuffle: bool,
    repeat: Repeat,
}

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            order: Vec::new(),
            position: 0,
            queued: VecDeque::new(),
            playing_queued: None,
            shuffle: false,
            repeat: Repeat::Off,
        }
    }
}

impl<T: Clone> Queue<T> {
    /// Replaces the list and starts at `start`, or anywhere when shuffling
    /// and nothing was picked. What the user queued stays.
    pub fn open(&mut self, items: Vec<T>, start: Option<usize>) {
        self.order = (0..items.len()).collect();
        self.items = items;
        self.playing_queued = None;
        self.position = start.unwrap_or(0).min(self.items.len().saturating_sub(1));
        if self.shuffle {
            if start.is_none() && !self.items.is_empty() {
                self.position = rand::random_range(0..self.items.len());
            }
            self.mix();
        }
    }

    pub fn current(&self) -> Option<&T> {
        self.playing_queued
            .as_ref()
            .or_else(|| self.items.get(*self.order.get(self.position)?))
    }

    /// Changes the current item, such as when more is known about it.
    pub fn for_each(&mut self, change: impl FnMut(&mut T)) {
        self.items
            .iter_mut()
            .chain(&mut self.queued)
            .chain(&mut self.playing_queued)
            .for_each(change);
    }

    /// Moves on. `ended` is false when the user skips, which also leaves an
    /// item that repeats. `None` is the end; the current item stays.
    pub fn advance(&mut self, ended: bool) -> Option<&T> {
        if !(ended && self.repeat == Repeat::One) {
            if let Some(next) = self.queued.pop_front() {
                self.playing_queued = Some(next);
            } else {
                self.position = self.following()?;
                self.playing_queued = None;
            }
        }
        self.current()
    }

    /// What `advance(true)` would return.
    pub fn peek(&self) -> Option<&T> {
        if self.repeat == Repeat::One {
            return self.current();
        }
        self.queued
            .front()
            .or_else(|| self.items.get(*self.order.get(self.following()?)?))
    }

    fn following(&self) -> Option<usize> {
        let next = self.position + 1;
        if next < self.order.len() {
            Some(next)
        } else {
            (self.repeat != Repeat::Off && !self.order.is_empty()).then_some(0)
        }
    }

    /// Goes back; at the beginning, the first item starts over.
    pub fn back(&mut self) -> Option<&T> {
        if self.order.is_empty() {
            // Without a list, there is only what was queued.
            return self.current();
        }
        // A queued item is not part of the list, so its place is the current.
        if self.playing_queued.take().is_none() {
            self.position = match self.position.checked_sub(1) {
                Some(position) => position,
                None if self.repeat == Repeat::Off => 0,
                None => self.order.len().saturating_sub(1),
            };
        }
        self.current()
    }

    pub fn enqueue(&mut self, item: T) {
        self.queued.push_back(item);
    }

    /// These play before anything else that was queued, in their order.
    pub fn enqueue_next(&mut self, items: Vec<T>) {
        for item in items.into_iter().rev() {
            self.queued.push_front(item);
        }
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn set_shuffle(&mut self, shuffle: bool) {
        if self.shuffle == shuffle {
            return;
        }
        self.shuffle = shuffle;
        if shuffle {
            self.mix();
        } else if let Some(&index) = self.order.get(self.position) {
            self.order = (0..self.items.len()).collect();
            self.position = index;
        }
    }

    /// The current item comes first, so that all others are still to come.
    fn mix(&mut self) {
        if self.order.is_empty() {
            return;
        }
        let current = self.order.remove(self.position);
        self.order.shuffle(&mut rand::rng());
        self.order.insert(0, current);
        self.position = 0;
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    /// How many of [`Self::upcoming`] were added by the user.
    pub fn queued_len(&self) -> usize {
        self.queued.len()
    }

    /// Everything still to come: first what was queued, then the list.
    pub fn upcoming(&self) -> impl Iterator<Item = &T> {
        let rest = self.order.get(self.position + 1..).unwrap_or_default();
        self.queued
            .iter()
            .chain(rest.iter().filter_map(|index| self.items.get(*index)))
    }

    /// Skips to an entry of [`Self::upcoming`]. Queued items before it go.
    pub fn jump(&mut self, index: usize) -> Option<&T> {
        if index < self.queued.len() {
            self.queued.drain(..index);
            self.playing_queued = self.queued.pop_front();
        } else {
            let position = self.position + 1 + index - self.queued.len();
            if position >= self.order.len() {
                return None;
            }
            self.playing_queued = None;
            self.position = position;
        }
        self.current()
    }

    /// Takes an entry out of [`Self::upcoming`].
    pub fn remove(&mut self, index: usize) {
        if index < self.queued.len() {
            self.queued.remove(index);
        } else {
            let position = self.position + 1 + index - self.queued.len();
            if position < self.order.len() {
                self.order.remove(position);
            }
        }
    }

    /// Puts one of `items` after every `between` that are still to come from
    /// the list.
    pub fn mix_in(&mut self, items: Vec<T>, between: usize) {
        let mut at = self.position + 1 + between;
        for item in items {
            if at > self.order.len() {
                break;
            }
            self.items.push(item);
            self.order.insert(at, self.items.len() - 1);
            at += between + 1;
        }
    }

    /// Takes items out of the list for good. The current one stays.
    pub fn leave_out(&mut self, gone: impl Fn(&T) -> bool) {
        let current = self.order.get(self.position).copied();
        let mut left = 0;
        let places: Vec<Option<usize>> = (0..self.items.len())
            .map(|index| {
                let stays = Some(index) == current || !gone(&self.items[index]);
                left += usize::from(stays);
                stays.then(|| left - 1)
            })
            .collect();
        let mut index = 0;
        self.items.retain(|_| {
            index += 1;
            places[index - 1].is_some()
        });
        let before = self.order.iter().take(self.position);
        self.position = before.filter(|index| places[**index].is_some()).count();
        self.order = self
            .order
            .iter()
            .filter_map(|index| places[*index])
            .collect();
    }

    /// Puts `next` in place of the first `among` of [`Self::upcoming`]. The
    /// first `queued` of them play before the list.
    pub fn arrange(
        &mut self,
        next: Vec<T>,
        queued: usize,
        among: usize,
        same: impl Fn(&T, &T) -> bool,
    ) {
        let rest = self.queued.split_off(among.min(self.queued.len()));
        let among = among - self.queued.len();
        // All of it plays before what is still queued.
        let queued = if rest.is_empty() { queued } else { next.len() };
        let mut next = next.into_iter();
        self.queued = next.by_ref().take(queued).chain(rest).collect();
        let first = (self.position + 1).min(self.order.len());
        let last = (first + among).min(self.order.len());
        let mut before: Vec<usize> = self.order.drain(first..last).collect();
        for (place, item) in next.enumerate() {
            let known = before.iter().position(|i| same(&self.items[*i], &item));
            let index = match known {
                Some(known) => before.remove(known),
                None => {
                    self.items.push(item);
                    self.items.len() - 1
                }
            };
            self.order.insert(first + place, index);
        }
    }

    /// Moves an entry of [`Self::upcoming`]. Across the border between the
    /// two parts, it becomes part of the other.
    pub fn reorder(&mut self, from: usize, to: usize) {
        let queued = self.queued.len();
        match (from < queued, to < queued) {
            (true, true) => {
                if let Some(item) = self.queued.remove(from) {
                    self.queued.insert(to, item);
                }
            }
            (false, false) => {
                let first = self.position + 1;
                let (from, to) = (first + from - queued, first + to - queued);
                if from < self.order.len() && to < self.order.len() {
                    let index = self.order.remove(from);
                    self.order.insert(to, index);
                }
            }
            (false, true) => {
                let from = self.position + 1 + from - queued;
                if from < self.order.len() {
                    let index = self.order.remove(from);
                    self.queued.insert(to, self.items[index].clone());
                }
            }
            (true, false) => {
                // There, it has no place in the list to go back to.
                if let Some(item) = self.queued.remove(from) {
                    self.items.push(item);
                    let to = (self.position + 1 + to - self.queued.len()).min(self.order.len());
                    self.order.insert(to, self.items.len() - 1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(start: usize) -> Queue<u32> {
        let mut queue = Queue::default();
        queue.open((0..5).collect(), Some(start));
        queue
    }

    fn next(queue: &Queue<u32>) -> Vec<u32> {
        queue.upcoming().copied().collect()
    }

    #[test]
    fn plays_next_before_what_is_queued() {
        let mut queue = queue(0);
        queue.enqueue(10);
        queue.enqueue_next(vec![20, 21]);
        assert_eq!(next(&queue), [20, 21, 10, 1, 2, 3, 4]);
        assert_eq!(queue.queued_len(), 3);
        assert_eq!(queue.advance(true), Some(&20));
        queue.enqueue_next(vec![30]);
        assert_eq!(next(&queue), [30, 21, 10, 1, 2, 3, 4]);
    }

    #[test]
    fn plays_in_order_and_ends() {
        let mut queue = queue(3);
        assert_eq!(queue.current(), Some(&3));
        assert_eq!(queue.peek(), Some(&4));
        assert_eq!(queue.advance(true), Some(&4));
        assert_eq!(queue.peek(), None);
        assert_eq!(queue.advance(true), None);
        assert_eq!(queue.current(), Some(&4));
        assert_eq!(Queue::<u32>::default().advance(false), None);
        assert_eq!(Queue::<u32>::default().back(), None);
    }

    #[test]
    fn takes_a_new_arrangement() {
        let same = |a: &u32, b: &u32| a == b;
        let mut queue = queue(0);
        queue.enqueue(10);
        // Somebody queued 11 and moved 2 up. They only knew the first three.
        queue.arrange(vec![10, 11, 2, 1], 2, 3, same);
        assert_eq!(next(&queue), [10, 11, 2, 1, 3, 4]);
        assert_eq!(queue.queued_len(), 2);
        queue.arrange(vec![7], 0, 6, same);
        assert_eq!(next(&queue), [7]);
        let mut empty = Queue::default();
        empty.arrange(vec![1, 2], 1, 50, same);
        assert_eq!(empty.queued_len(), 1);
        // More is queued than they knew.
        (0..3).for_each(|item| queue.enqueue(item));
        queue.arrange(vec![9], 0, 2, same);
        assert_eq!(next(&queue), [9, 2, 7]);
    }

    #[test]
    fn what_is_queued_without_a_list_stays_when_going_back() {
        let mut queue = Queue::default();
        assert_eq!(queue.back(), None);
        queue.enqueue(1);
        assert_eq!(queue.advance(false), Some(&1));
        assert_eq!(queue.back(), Some(&1));
        assert_eq!(queue.current(), Some(&1));
    }

    #[test]
    fn repeats() {
        let mut queue = queue(4);
        queue.set_repeat(Repeat::All);
        assert_eq!(queue.peek(), Some(&0));
        assert_eq!(queue.advance(true), Some(&0));
        assert_eq!(queue.back(), Some(&4));
        queue.set_repeat(Repeat::One);
        assert_eq!(queue.peek(), Some(&4));
        assert_eq!(queue.advance(true), Some(&4));
        assert_eq!(queue.advance(false), Some(&0), "skipping leaves it");
    }

    #[test]
    fn queued_items_play_first_and_the_list_goes_on() {
        let mut queue = queue(1);
        queue.enqueue(10);
        queue.enqueue(11);
        assert_eq!(next(&queue), [10, 11, 2, 3, 4]);
        assert_eq!(queue.advance(true), Some(&10));
        assert_eq!(queue.back(), Some(&1));
        assert_eq!(queue.advance(true), Some(&11));
        assert_eq!(queue.advance(true), Some(&2));
    }

    #[test]
    fn shuffle_plays_everything_once_and_goes_back_to_the_order() {
        let mut queue = queue(2);
        queue.set_shuffle(true);
        assert_eq!(queue.current(), Some(&2));
        let mut rest = next(&queue);
        rest.sort_unstable();
        assert_eq!(rest, [0, 1, 3, 4]);
        let now = *queue.advance(true).unwrap();
        queue.set_shuffle(false);
        assert_eq!(queue.current(), Some(&now));
        assert_eq!(next(&queue), (now + 1..5).collect::<Vec<_>>());
    }

    #[test]
    fn shuffled_lists_start_where_the_user_wants() {
        let mut queue = Queue::default();
        queue.set_shuffle(true);
        queue.open((0..50).collect(), Some(7));
        assert_eq!(queue.current(), Some(&7));
        assert_eq!(queue.upcoming().count(), 49);
        queue.open(Vec::<u32>::new(), None);
        assert_eq!(queue.current(), None);
    }

    #[test]
    fn mixes_something_in_and_out_again() {
        let mut queue = queue(0);
        queue.mix_in(vec![20, 21, 22, 23], 2);
        assert_eq!(next(&queue), [1, 2, 20, 3, 4, 21]);
        queue.advance(true);
        queue.advance(true);
        assert_eq!(queue.advance(true), Some(&20));
        // It plays, so it stays.
        queue.leave_out(|n| *n >= 20);
        assert_eq!(queue.current(), Some(&20));
        assert_eq!(next(&queue), [3, 4]);
        queue.advance(true);
        queue.leave_out(|n| *n >= 20);
        assert_eq!(queue.current(), Some(&3));
        assert_eq!(queue.back(), Some(&2));
        Queue::<u32>::default().leave_out(|_| true);
    }

    #[test]
    fn edits_what_is_next() {
        let mut queue = queue(0);
        queue.enqueue(10);
        queue.enqueue(11);
        queue.reorder(0, 1);
        assert_eq!(next(&queue), [11, 10, 1, 2, 3, 4]);
        queue.reorder(5, 2);
        assert_eq!(next(&queue), [11, 10, 4, 1, 2, 3]);
        queue.reorder(3, 0);
        assert_eq!(next(&queue), [1, 11, 10, 4, 2, 3]);
        queue.reorder(1, 4);
        assert_eq!(next(&queue), [1, 10, 4, 2, 11, 3]);
        queue.remove(0);
        queue.remove(1);
        assert_eq!(next(&queue), [10, 2, 11, 3]);
        assert_eq!(queue.jump(2), Some(&11));
        assert_eq!(next(&queue), [10, 3]);
        assert_eq!(queue.jump(9), None);
        queue.remove(9);
        queue.reorder(9, 9);
    }
}
