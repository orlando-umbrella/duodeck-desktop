'use strict';

// A fake child_process.spawn for the keep-awake tests: it records every call (program, argv, options) and
// hands back fake children whose kill() is observable. The plugin never uses a shell, so neither does this.
function createFakeSpawner() {
  const calls = [];
  const children = [];
  return {
    calls,
    children,
    spawn(program, argv, options) {
      calls.push({ program, argv, options });
      const child = {
        program,
        argv,
        killed: false,
        killSignals: [],
        listeners: {},
        on(event, fn) {
          (this.listeners[event] ||= []).push(fn);
        },
        emit(event, ...args) {
          for (const fn of this.listeners[event] || []) fn(...args);
        },
        kill(signal = 'SIGTERM') {
          this.killed = true;
          this.killSignals.push(signal);
        },
      };
      children.push(child);
      return child;
    },
  };
}

module.exports = { createFakeSpawner };
