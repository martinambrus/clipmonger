// Shell glue: Gio Unix-socket client. Async only — never blocks the Shell main loop.
// VERIFY (T-702): Gio.SocketClient/DataInputStream async shapes on GNOME 46-51.
import Gio from 'gi://Gio?version=2.0';
import GLib from 'gi://GLib?version=2.0';
import { decodeEnvelope, encodeEnvelope, createIdGen, helloRequest, pingRequest, configGetRequest, eventsSubscribeRequest, DaemonDecisionError, TransportError, RequestTimeoutError, REQUEST_TIMEOUT_MS, } from './codec.js';
import { Relay } from './relay.js';
import { hasPrivacyConfig } from './config.js';
// A queued frame can wait through many healthy writes. Only a queue that
// stops making progress needs this longer guard, including notifications.
const WRITE_QUEUE_TIMEOUT_MS = 60000;
export const systemClock = {
    now: () => GLib.get_monotonic_time() / 1000,
    setTimeout: (fn, ms) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { fn(); return GLib.SOURCE_REMOVE; }),
    clearTimeout: (h) => { if (h)
        GLib.source_remove(h); },
};
function readTextFile(path) {
    try {
        const [ok, bytes] = Gio.File.new_for_path(path).load_contents(null);
        if (!ok)
            return null;
        return new TextDecoder().decode(bytes);
    }
    catch {
        return null;
    }
}
/** G-F1: default profile = data_dir()/clipmonger; pref `profile-dir` overrides. Re-resolved on every connect. */
export function discoverDaemon(profileDirPref) {
    const profile = profileDirPref || `${GLib.get_user_data_dir()}/clipmonger`;
    const rendezvousRaw = readTextFile(`${profile}/rendezvous.json`);
    const tokenRaw = readTextFile(`${profile}/token`);
    if (!rendezvousRaw || tokenRaw === null)
        return null;
    try {
        const rendezvous = JSON.parse(rendezvousRaw);
        if (!rendezvous.socket)
            return null;
        return { socket: rendezvous.socket, token: tokenRaw.trim() };
    }
    catch {
        return null;
    }
}
export class IpcClient {
    relay;
    nextId = createIdGen('e');
    onConfig = () => { };
    captureReady = false;
    configSerial = 0;
    configTimer = null;
    loggedConfigWait = null;
    loggedTrouble = null;
    configRetryTimer = null;
    configAttempt = 0;
    onEvent = () => { };
    conn = null;
    out = null;
    input = null;
    writes = Promise.resolve();
    socketEpoch = 0;
    queuedWrites = 0;
    queueTimer = null;
    cancellable = new Gio.Cancellable();
    profileDirPref;
    constructor(profileDirPref = '') {
        this.profileDirPref = profileDirPref;
        this.relay = new Relay({
            clock: systemClock,
            onIntent: (intent) => {
                if (intent.type === 'capture-paused')
                    console.warn(`clipmonger: capture paused (${intent.reason})`);
                else if (intent.type === 'capture-resumed')
                    console.log('clipmonger: capture resumed');
                else if (intent.type === 'connect')
                    void this.connect();
                else if (intent.type === 'close')
                    this.closeSocket();
                else if (intent.type === 'send-hello')
                    void this.sendHello();
                else if (intent.type === 'send' && intent.method === 'ping')
                    void this.request(pingRequest(this.nextId())).then(() => this.relay.handlePong()).catch(() => { });
                else if (intent.type === 'send' && intent.method === 'events.subscribe')
                    void this.request(eventsSubscribeRequest(this.nextId())).catch(() => { });
                else if (intent.type === 'send' && intent.method === 'config.get')
                    void this.refreshConfig();
            },
        });
    }
    async refreshConfig() {
        const epoch = this.socketEpoch;
        const serial = ++this.configSerial;
        this.captureReady = false;
        if (this.configTimer !== null)
            systemClock.clearTimeout(this.configTimer);
        if (this.configRetryTimer !== null)
            systemClock.clearTimeout(this.configRetryTimer);
        this.configRetryTimer = null;
        // A reachable daemon may have a newer denylist. Keep capture closed
        // until its config arrives; diagnose the wait once until config recovers.
        this.configTimer = systemClock.setTimeout(() => {
            this.configTimer = null;
            if (epoch === this.socketEpoch && serial === this.configSerial)
                this.warnConfig('unanswered');
        }, 3000);
        try {
            const result = await this.request(configGetRequest(this.nextId()));
            if (epoch !== this.socketEpoch || serial !== this.configSerial)
                return;
            if (!hasPrivacyConfig(result)) {
                this.retryConfig('invalid', epoch, serial);
                return;
            }
            this.onConfig(result);
            this.captureReady = true;
        }
        catch {
            if (epoch !== this.socketEpoch || serial !== this.configSerial)
                return;
            // The extension marks readiness after applying privacy even if a later
            // settings or hotkey operation fails. Only an unapplied config retries.
            if (!this.captureReady)
                this.retryConfig('error', epoch, serial);
            else
                console.warn('clipmonger: config privacy applied; later settings update failed');
        }
        finally {
            if (epoch === this.socketEpoch && serial === this.configSerial && this.captureReady) {
                this.loggedConfigWait = null;
                this.configAttempt = 0;
                if (this.configTimer !== null)
                    systemClock.clearTimeout(this.configTimer);
                this.configTimer = null;
            }
        }
    }
    warnConfig(reason) {
        if (this.loggedConfigWait === reason)
            return;
        this.loggedConfigWait = reason;
        console.warn(`clipmonger: config ${reason}; capture remains off until valid config arrives`);
    }
    retryConfig(reason, epoch, serial) {
        if (this.configTimer !== null)
            systemClock.clearTimeout(this.configTimer);
        this.configTimer = null;
        this.warnConfig(reason);
        this.configRetryTimer = systemClock.setTimeout(() => {
            this.configRetryTimer = null;
            if (epoch === this.socketEpoch && serial === this.configSerial)
                void this.refreshConfig();
        }, this.relay.backoffDelayMs(this.configAttempt++));
    }
    start() { this.relay.start(); }
    async connect() {
        this.closeSocket();
        const epoch = this.socketEpoch;
        this.cancellable = new Gio.Cancellable();
        const found = discoverDaemon(this.profileDirPref);
        if (!found) {
            this.logTrouble('clipmonger: daemon not discovered (no rendezvous/token)');
            this.relay.handleDisconnect();
            return;
        }
        try {
            const client = new Gio.SocketClient();
            const address = Gio.UnixSocketAddress.new(found.socket);
            const connection = await new Promise((resolve, reject) => client.connect_async(address, this.cancellable, (c, res) => {
                try {
                    resolve(c.connect_finish(res));
                }
                catch (e) {
                    reject(e);
                }
            }));
            if (epoch !== this.socketEpoch) {
                // Cancellation may still deliver a successful socket on a later turn.
                try {
                    connection.close(null);
                }
                catch { /* already closed */ }
                return;
            }
            this.conn = connection;
            this.out = Gio.DataOutputStream.new(this.conn.get_output_stream());
            this.input = Gio.DataInputStream.new(this.conn.get_input_stream());
            this._token = found.token;
            this._socket = found.socket;
            this.relay.handleConnected();
            void this.readLoop();
        }
        catch (e) {
            if (epoch !== this.socketEpoch)
                return;
            this.closeSocket();
            this.logTrouble(`clipmonger: connect failed: ${e instanceof Error ? e.message : String(e)}`);
            this.relay.handleDisconnect();
        }
    }
    /** Reconnecting repeats every few seconds: say what is wrong only when it changes. */
    logTrouble(message) {
        if (this.loggedTrouble === message)
            return;
        this.loggedTrouble = message;
        console.log(message);
    }
    async sendHello() {
        const epoch = this.socketEpoch;
        try {
            const result = await this.request(helloRequest(this.nextId(), this._token ?? ''));
            if (epoch !== this.socketEpoch)
                return;
            void result;
            this.loggedTrouble = null;
            console.log(`clipmonger: connected to daemon at ${this._socket}`);
            this.relay.handleHelloOk();
        }
        catch (e) {
            if (epoch !== this.socketEpoch)
                return;
            const code = e instanceof Error ? e.message : 'auth_failed';
            this.logTrouble(`clipmonger: hello failed: ${code}`);
            this.relay.handleHelloError(code.includes('auth_failed') ? 'auth_failed' : code);
        }
    }
    request(env) {
        const pending = this.relay.registerPending(env.id);
        let timer = null;
        let active = true;
        const progress = () => {
            // The relay already allows three heartbeat misses before closing.
            if (!active || env.method === 'ping')
                return;
            if (timer !== null)
                systemClock.clearTimeout(timer);
            // Uploads use acknowledged 256 KiB blob frames. Renew on native write
            // progress so slow, working uploads have no total-duration deadline.
            timer = systemClock.setTimeout(() => {
                timer = null;
                if (this.relay.rejectResponse(env.id, new RequestTimeoutError())) {
                    // Cancel queued or partial writes before another frame can use them.
                    this.closeSocket();
                    this.relay.handleDisconnect();
                }
            }, REQUEST_TIMEOUT_MS);
        };
        const promise = pending.finally(() => { active = false; if (timer !== null)
            systemClock.clearTimeout(timer); timer = null; });
        try {
            void this.writeLine(encodeEnvelope(env).bytes, progress).catch(error => this.relay.rejectResponse(env.id, error));
        }
        catch (error) {
            this.relay.rejectResponse(env.id, error);
        }
        return promise;
    }
    notify(env) {
        try {
            void this.writeLine(encodeEnvelope(env).bytes).catch(() => { });
        }
        catch { /* relay records failure upstream */ }
    }
    writeLine(bytes, progress = () => { }) {
        const output = this.out;
        const epoch = this.socketEpoch;
        const cancellable = this.cancellable;
        if (!output)
            return Promise.reject(new TransportError('not connected'));
        if (this.queuedWrites++ === 0)
            this.queueProgress();
        const write = this.writes.then(async () => {
            if (epoch !== this.socketEpoch || output !== this.out)
                throw new TransportError('disconnected');
            // A request owns its inactivity deadline only once its frame can write.
            // Waiting behind another progressing frame must not close that socket.
            progress();
            try {
                // Bound each operation so a large frame lets Shell handle other events.
                for (let offset = 0; offset < bytes.length; offset += 65536) {
                    if (epoch !== this.socketEpoch || output !== this.out)
                        throw new Error('disconnected');
                    await this.writeBytes(output, bytes.subarray(offset, offset + 65536), cancellable, () => {
                        if (epoch !== this.socketEpoch || output !== this.out)
                            return;
                        this.queueProgress();
                        progress();
                    });
                }
            }
            catch (error) {
                // A partial frame cannot be followed by another message on this socket.
                if (epoch === this.socketEpoch && output === this.out) {
                    this.closeSocket();
                    this.relay.handleDisconnect();
                }
                throw new TransportError(error instanceof Error ? error.message : String(error));
            }
        }).finally(() => {
            if (epoch === this.socketEpoch && --this.queuedWrites === 0) {
                if (this.queueTimer !== null)
                    systemClock.clearTimeout(this.queueTimer);
                this.queueTimer = null;
            }
        });
        // Gio permits only one pending operation; notifications share the same queue.
        this.writes = write.catch(() => { });
        return write;
    }
    queueProgress() {
        if (this.queueTimer !== null)
            systemClock.clearTimeout(this.queueTimer);
        this.queueTimer = systemClock.setTimeout(() => {
            this.queueTimer = null;
            this.closeSocket();
            this.relay.handleDisconnect();
        }, WRITE_QUEUE_TIMEOUT_MS);
    }
    async writeBytes(output, bytes, cancellable, progress) {
        // GLib.Bytes owns its copy for the entire asynchronous operation in gjs.
        let offset = 0;
        while (offset < bytes.length) {
            const owned = GLib.Bytes.new(bytes.subarray(offset));
            const written = await new Promise((resolve, reject) => {
                output.write_bytes_async(owned, GLib.PRIORITY_DEFAULT, cancellable, (stream, result) => {
                    try {
                        const written = stream.write_bytes_finish(result);
                        if (written <= 0 || written > bytes.length - offset)
                            throw new Error('incomplete socket write');
                        // Mark completion in the native callback, before another socket
                        // callback can reject an already-delivered request.
                        progress(written);
                        resolve(written);
                    }
                    catch (error) {
                        reject(error);
                    }
                });
            });
            offset += written;
        }
    }
    async readLoop() {
        const input = this.input;
        const cancellable = this.cancellable;
        const epoch = this.socketEpoch;
        try {
            while (epoch === this.socketEpoch) {
                const line = await new Promise((resolve, reject) => input.read_line_async(GLib.PRIORITY_DEFAULT, cancellable, (s, res) => {
                    try {
                        const [text] = s.read_line_finish_utf8(res);
                        resolve(text);
                    }
                    catch (e) {
                        reject(e);
                    }
                }));
                if (epoch !== this.socketEpoch)
                    return;
                if (line === null)
                    break;
                let env;
                try {
                    env = decodeEnvelope(line);
                }
                catch {
                    continue;
                }
                if (env.kind === 'res') {
                    if (env.error)
                        this.relay.rejectResponse(env.id, new DaemonDecisionError(env.error.code));
                    else
                        this.relay.resolveResponse(env.id, env.result);
                }
                else if (env.kind === 'event') {
                    this.relay.handleEvent(env.method);
                    this.onEvent(env);
                }
            }
        }
        catch { /* fall through to disconnect */ }
        if (epoch === this.socketEpoch) {
            this.closeSocket();
            this.relay.handleDisconnect();
        }
    }
    closeSocket() {
        this.captureReady = false;
        if (this.configRetryTimer !== null)
            systemClock.clearTimeout(this.configRetryTimer);
        this.configRetryTimer = null;
        this.configAttempt = 0;
        if (this.configTimer !== null)
            systemClock.clearTimeout(this.configTimer);
        this.configTimer = null;
        if (this.queueTimer !== null)
            systemClock.clearTimeout(this.queueTimer);
        this.queueTimer = null;
        this.queuedWrites = 0;
        this.socketEpoch++;
        this.writes = Promise.resolve();
        this.cancellable.cancel();
        try {
            this.conn?.close(null);
        }
        catch { /* already closed */ }
        this.conn = null;
        this.out = null;
        this.input = null;
    }
    disable() { this.relay.disable(); this.closeSocket(); }
}
