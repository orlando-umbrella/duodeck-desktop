// DuoDeck first-party plugin template: plain Node 24, no dependencies (Node has WebSocket built in).
// The engine starts this file with the Elgato SDK arguments: -port, -pluginUUID, -registerEvent, -info.
// It speaks the Elgato SDK WebSocket protocol (https://docs.elgato.com/sdk) and DuoDeck's declared live face:
// a key whose manifest declares "Live": "onoff" may send setFeedback { on: true|false } to draw its state.
'use strict';

const arg = (name) => {
  const i = process.argv.indexOf(`-${name}`);
  return i >= 0 ? process.argv[i + 1] : undefined;
};
const port = arg('port');
const pluginUUID = arg('pluginUUID');
const registerEvent = arg('registerEvent');
if (!port || !pluginUUID || !registerEvent) {
  console.error('plugin.js: started without -port, -pluginUUID and -registerEvent');
  process.exit(1);
}

// One state per key (context). Settings arrive with every event, edited on the phone from the declared form.
const keys = new Map();
const socket = new WebSocket(`ws://127.0.0.1:${port}`);
const send = (message) => socket.send(JSON.stringify(message));

function show(context) {
  const key = keys.get(context);
  send({ event: 'setFeedback', context, payload: { on: key.on } });
  send({ event: 'setTitle', context, payload: { title: `${key.settings.label || 'Lamp'}\n${key.on ? 'On' : 'Off'}` } });
}

socket.addEventListener('open', () => send({ event: registerEvent, uuid: pluginUUID }));
socket.addEventListener('close', () => process.exit(0));
socket.addEventListener('message', (frame) => {
  let message;
  try {
    message = JSON.parse(frame.data);
  } catch {
    return;
  }
  const { event, context, payload = {} } = message;
  const settings = payload.settings || {};
  switch (event) {
    case 'willAppear':
      keys.set(context, { on: keys.get(context)?.on ?? settings.startOn === true, settings });
      show(context);
      break;
    case 'didReceiveSettings':
      if (keys.has(context)) {
        keys.get(context).settings = settings;
        show(context);
      }
      break;
    case 'keyDown': {
      const key = keys.get(context) ?? { on: false, settings };
      key.settings = settings;
      key.on = settings.step === 'on' ? true : settings.step === 'off' ? false : !key.on;
      keys.set(context, key);
      show(context);
      break;
    }
    case 'willDisappear':
      keys.delete(context);
      break;
    default:
      break;
  }
});
