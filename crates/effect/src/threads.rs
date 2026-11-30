//! The thread-backed runtime: the one place Control starts OS threads. Every
//! job and service gets its own thread, named when the work is named.
use crate::spawn::{Job, Kind, Scoped, Spawn, Stopped};
use std::{io, thread::Builder};

pub struct Threads;

fn builder(name: Option<&str>) -> Builder {
    name.map_or_else(Builder::new, |name| Builder::new().name(name.to_owned()))
}

impl Spawn for Threads {
    fn start(&self, _: Kind, name: Option<&str>, job: Job) -> io::Result<()> {
        builder(name).spawn(job).map(drop)
    }
    fn scope(&self, beside: Vec<Scoped<'_>>, here: &mut dyn FnMut()) -> Vec<Result<(), Stopped>> {
        std::thread::scope(|scope| {
            let started = beside
                .into_iter()
                .map(|job| Builder::new().spawn_scoped(scope, job))
                .collect::<Vec<_>>();
            here();
            started
                .into_iter()
                .map(|thread| {
                    thread
                        .map_err(|_| Stopped::Unstarted)
                        .and_then(|thread| thread.join().map_err(|_| Stopped::Panicked))
                })
                .collect()
        })
    }
}
