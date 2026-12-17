'use strict';

// A manual clock for the website-check tests: setTimeout/clearTimeout fakes plus advance(ms), which fires
// the due callbacks in order (including ones scheduled from inside a callback) and moves the clock to the
// target. `now` reads the clock, so the tests can time a check by advancing while it is in flight.
function createFakeClock() {
  let now = 0;
  let sequence = 0;
  const jobs = new Map(); // id -> { at, fn }

  return {
    setTimeout(fn, ms) {
      const id = ++sequence;
      jobs.set(id, { at: now + ms, fn });
      return id;
    },
    clearTimeout(id) {
      jobs.delete(id);
    },
    get pending() {
      return jobs.size;
    },
    get now() {
      return now;
    },
    advance(ms) {
      const target = now + ms;
      for (;;) {
        let nextId = null;
        let next = null;
        for (const [id, job] of jobs) {
          if (job.at <= target && (next === null || job.at < next.at)) {
            next = job;
            nextId = id;
          }
        }
        if (next === null) break;
        now = next.at;
        jobs.delete(nextId);
        next.fn();
      }
      now = target;
    },
  };
}

module.exports = { createFakeClock };
