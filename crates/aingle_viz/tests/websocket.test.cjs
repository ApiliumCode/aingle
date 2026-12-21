const assert = require('node:assert/strict');
const { Console } = require('node:console');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { PassThrough } = require('node:stream');
const test = require('node:test');
const { runInNewContext } = require('node:vm');

test('handler errors preserve literal WebSocket event names and the exception', () => {
    const output = new PassThrough();
    const window = {};
    const source = readFileSync(join(__dirname, '../web/js/websocket.js'), 'utf8');
    runInNewContext(source, { window, console: new Console(output), WebSocket: class {} });

    const manager = new window.WebSocketManager('ws://localhost');
    const type = 'update %d %s';
    manager.on(type, () => { throw new Error('handler failed'); });
    manager.connect();
    manager.ws.onmessage({ data: JSON.stringify({ type }) });

    const message = output.read().toString();
    assert.ok(message.includes(type), 'the event name must be literal');
    assert.match(message, /handler failed/);
});
