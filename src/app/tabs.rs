//! The open tabs, each in a window of its own: by the window's key, by the number
//! its mailbox wakes the app with, and the one the user is in.

use std::collections::HashMap;
use std::hash::Hash;

/// The open tabs. Numbers count from 1 in the order tabs are made and are never
/// used again.
pub struct Tabs<K, T> {
    by_key: HashMap<K, (u64, T)>,
    keys: HashMap<u64, K>,
    current: Option<K>,
    next: u64,
}

impl<K, T> Default for Tabs<K, T> {
    fn default() -> Self {
        Tabs {
            by_key: HashMap::new(),
            keys: HashMap::new(),
            current: None,
            next: 1,
        }
    }
}

impl<K: Copy + Eq + Hash, T> Tabs<K, T> {
    /// The number the next tab gets: its mailbox wakes the app with it before the
    /// tab is in.
    pub fn next_number(&self) -> u64 {
        self.next
    }

    /// Puts a tab in, and gives its number.
    pub fn insert(&mut self, key: K, tab: T) -> u64 {
        let number = self.next;
        self.next += 1;
        self.keys.insert(number, key);
        self.by_key.insert(key, (number, tab));
        number
    }

    /// Takes a tab out. One that is gone already is nothing. When it was the current
    /// one, none is current until one is set.
    pub fn remove(&mut self, key: &K) -> Option<T> {
        let (number, tab) = self.by_key.remove(key)?;
        self.keys.remove(&number);
        if self.current.as_ref() == Some(key) {
            self.current = None;
        }
        Some(tab)
    }

    /// The key of the tab with this number, while it is open.
    pub fn find(&self, number: u64) -> Option<K> {
        self.keys.get(&number).copied()
    }

    /// The number of an open tab.
    #[cfg(any(test, feature = "automation"))]
    pub fn number(&self, key: &K) -> Option<u64> {
        self.by_key.get(key).map(|(number, _)| *number)
    }

    /// The tab the user is in.
    pub fn current(&self) -> Option<K> {
        self.current
    }

    /// Makes a tab the one the user is in; a tab that is not open is ignored.
    pub fn set_current(&mut self, key: K) {
        if self.by_key.contains_key(&key) {
            self.current = Some(key);
        }
    }

    #[cfg_attr(not(feature = "automation"), allow(dead_code))]
    pub fn current_mut(&mut self) -> Option<&mut T> {
        let key = self.current?;
        self.get_mut(&key)
    }

    pub fn get(&self, key: &K) -> Option<&T> {
        self.by_key.get(key).map(|(_, tab)| tab)
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut T> {
        self.by_key.get_mut(key).map(|(_, tab)| tab)
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.by_key.values().map(|(_, tab)| tab)
    }

    /// Frame scheduling needs no tab order or temporary key list.
    pub fn numbered_mut(&mut self) -> impl Iterator<Item = (u64, &mut T)> {
        self.by_key.values_mut().map(|(number, tab)| (*number, tab))
    }

    /// The keys of the open tabs, from the first made to the last.
    pub fn keys(&self) -> Vec<K> {
        let mut numbered: Vec<(u64, K)> = self
            .by_key
            .iter()
            .map(|(key, (number, _))| (*number, *key))
            .collect();
        numbered.sort_by_key(|(number, _)| *number);
        numbered.into_iter().map(|(_, key)| key).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_are_numbered_and_one_is_current() {
        let mut tabs: Tabs<char, &str> = Tabs::default();
        assert_eq!(tabs.next_number(), 1);
        assert_eq!(tabs.insert('a', "first"), 1);
        assert_eq!(tabs.insert('b', "second"), 2);
        assert_eq!(tabs.current(), None);
        tabs.set_current('z');
        assert_eq!(tabs.current(), None, "a tab that is not open");
        tabs.set_current('b');
        assert_eq!(tabs.current(), Some('b'));
        assert_eq!(tabs.current_mut().map(|tab| *tab), Some("second"));
        assert_eq!((tabs.number(&'a'), tabs.find(2)), (Some(1), Some('b')));
        assert_eq!(tabs.remove(&'b'), Some("second"));
        assert_eq!(tabs.current(), None);
        assert_eq!(tabs.find(2), None);
        assert_eq!(tabs.insert('c', "third"), 3, "numbers are never used again");
        assert_eq!(tabs.keys(), ['a', 'c']);
    }

    #[test]
    fn closing_twice_is_closing_once() {
        let mut tabs: Tabs<char, &str> = Tabs::default();
        tabs.insert('a', "first");
        tabs.insert('b', "second");
        assert_eq!(tabs.find(1), Some('a'));
        assert_eq!(tabs.remove(&'a'), Some("first"));
        // Closed again: nothing happens, and the other is left.
        assert_eq!(tabs.remove(&'a'), None);
        assert!(!tabs.is_empty());
        // News for the tab that is gone finds no window.
        assert_eq!(tabs.find(1), None);
        assert_eq!(tabs.find(2), Some('b'));
        assert_eq!(tabs.remove(&'b'), Some("second"));
        assert!(tabs.is_empty());
    }
}
