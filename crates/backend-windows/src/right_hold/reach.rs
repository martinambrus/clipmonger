//! Integrity queries used by the hook: no messages to another process.

pub(super) trait IntegritySource {
    fn foreground(&self) -> Option<i64>;
    fn process_id(&self, window: i64) -> Option<u32>;
    fn level(&self, pid: u32) -> Option<u32>;
}

pub(super) struct Reach {
    own: Option<u32>,
    // A window handle can be reused by a different process. Cache failures too,
    // so an inaccessible foreground does not require opening its token again.
    foreground: Option<((i64, u32), Option<u32>)>,
}

impl Reach {
    pub const fn new(own: Option<u32>) -> Self {
        Self {
            own,
            foreground: None,
        }
    }

    /// Called once at hook startup, outside its callback.
    pub fn start(own: Option<u32>, events: &impl Fn(super::Event)) -> Self {
        if own.is_none() {
            events(super::Event::IntegrityUnknown { count: 1 });
        }
        Self::new(own)
    }

    fn higher(&self, level: Option<u32>) -> bool {
        match (self.own, level) {
            (Some(own), Some(other)) => other > own,
            // Preserve ordinary-window holds when our token cannot be read.
            (None, level) => level.is_some_and(|level| level > 0x2000),
            (Some(_), None) => true,
        }
    }

    pub fn pointer_out_of_reach(&self, source: &impl IntegritySource, window: i64) -> bool {
        self.higher(source.process_id(window).and_then(|pid| source.level(pid)))
    }

    pub fn foreground_out_of_reach(&mut self, source: &impl IntegritySource) -> bool {
        let Some(window) = source.foreground() else {
            self.foreground = None;
            return false;
        };
        let Some(pid) = source.process_id(window) else {
            self.foreground = None;
            return self.higher(None);
        };
        let key = (window, pid);
        let level = match self.foreground {
            Some((cached, level)) if cached == key => level,
            _ => {
                let level = source.level(pid);
                self.foreground = Some((key, level));
                level
            }
        };
        self.higher(level)
    }
}
