// Pure relay state machine: Disconnected/Connecting/Hello/Ready/Degraded.
// Fake clock + rng injected; no gi:// imports, no real timers.
import { TransportError } from './codec.js';
export class Relay {
    state = 'Disconnected';
    capturePaused = false;
    /** Successful handshakes distinguish report delivery connections. */
    connectionGeneration = 0;
    clock;
    rng;
    onIntent;
    heartbeatMs;
    missLimit;
    failureLimit;
    attempt = 0;
    misses = 0;
    failures = 0;
    captureTransportFailure = false;
    captureResumeAt = null;
    heartbeatTimer = null;
    reconnectTimer = null;
    disabled = false;
    pending = new Map();
    constructor(opts) {
        this.clock = opts.clock;
        this.rng = opts.rng ?? (() => 0.5);
        this.onIntent = opts.onIntent;
        this.heartbeatMs = opts.heartbeatMs ?? 15000;
        this.missLimit = opts.missLimit ?? 3;
        this.failureLimit = opts.failureLimit ?? 3;
    }
    emit(i) { if (!this.disabled)
        this.onIntent?.(i); }
    /**
     * Backoff 1s,2s,4s capped at 4s, +/-20% jitter. rng()=0.5 gives the exact sequence.
     * The cap keeps a just-started daemon within ~5s of the extension: on GNOME 48+
     * the daemon falls back to the GlobalShortcuts portal (and its dialog) after 10s.
     * An attempt with no daemon only reads the rendezvous file.
     */
    backoffDelayMs(attempt = this.attempt) {
        const base = Math.min(4000, 1000 * 2 ** attempt);
        return Math.round(base * (1 + (this.rng() * 0.4 - 0.2)));
    }
    start() {
        if (this.state !== 'Disconnected' && this.state !== 'Degraded')
            return;
        this.disabled = false;
        this.clearReconnect();
        this.state = 'Connecting';
        this.emit({ type: 'connect' });
    }
    handleConnected() {
        if (this.state !== 'Connecting')
            return;
        this.state = 'Hello';
        this.emit({ type: 'send-hello' });
    }
    handleHelloOk() {
        this.state = 'Ready';
        this.connectionGeneration++;
        this.attempt = 0;
        this.misses = 0;
        this.recordSuccess();
        // Resync ordering: subscribe, then config.get (executed by glue from these intents).
        this.emit({ type: 'send', method: 'events.subscribe' });
        this.emit({ type: 'send', method: 'config.get' });
        this.emit({ type: 'resync' });
        this.scheduleHeartbeat();
    }
    handleHelloError(code) {
        if (code === 'auth_failed')
            this.emit({ type: 'auth-error' });
        this.scheduleReconnect();
    }
    handleDisconnect() { if (this.state !== 'Disconnected')
        this.scheduleReconnect(); }
    scheduleReconnect() {
        this.clearHeartbeat();
        this.rejectAllPending(new TransportError('disconnected'));
        if (this.disabled) {
            this.state = 'Disconnected';
            return;
        }
        this.state = 'Degraded';
        const delay = this.backoffDelayMs();
        this.attempt++;
        this.clearReconnect();
        this.reconnectTimer = this.clock.setTimeout(() => { this.reconnectTimer = null; this.start(); }, delay);
    }
    scheduleHeartbeat() {
        this.clearHeartbeat();
        if (this.disabled || this.state !== 'Ready')
            return;
        this.heartbeatTimer = this.clock.setTimeout(() => {
            this.heartbeatTimer = null;
            if (this.state !== 'Ready')
                return;
            this.misses++;
            if (this.misses >= this.missLimit) {
                this.emit({ type: 'close' });
                this.scheduleReconnect();
                return;
            }
            this.emit({ type: 'send', method: 'ping' });
            this.scheduleHeartbeat();
        }, this.heartbeatMs);
    }
    /** Daemon push: `config.changed` re-reads the config (popup chord, filters). */
    handleEvent(method) {
        if (this.state === 'Ready' && method === 'config.changed')
            this.emit({ type: 'send', method: 'config.get' });
    }
    /** A pong (any ping response) resets the miss counter. */
    handlePong() { this.misses = 0; }
    get missedHeartbeats() { return this.misses; }
    get reconnectAttempt() { return this.attempt; }
    registerPending(id) {
        return new Promise((resolve, reject) => this.pending.set(id, { resolve, reject }));
    }
    /** Resolve by envelope id; out-of-order responses are normal. Returns false for unknown ids. */
    resolveResponse(id, result) {
        const p = this.pending.get(id);
        if (!p)
            return false;
        this.pending.delete(id);
        p.resolve(result);
        return true;
    }
    rejectResponse(id, error) {
        const p = this.pending.get(id);
        if (!p)
            return false;
        this.pending.delete(id);
        p.reject(error);
        return true;
    }
    get pendingCount() { return this.pending.size; }
    rejectAllPending(e) { for (const p of this.pending.values())
        p.reject(e); this.pending.clear(); }
    /** 3 consecutive capture/IPC failures -> capture-paused, emitted once until a success. */
    recordFailure(error) {
        this.failures++;
        if (error === undefined || error instanceof TransportError)
            this.captureTransportFailure = true;
        if (this.failures >= this.failureLimit && !this.capturePaused) {
            this.capturePaused = true;
            this.captureResumeAt = this.captureTransportFailure ? null : this.clock.now() + 30000;
            this.emit({ type: 'capture-paused', failures: this.failures, reason: this.captureTransportFailure ? 'transport' : 'local' });
        }
    }
    /** The existing capture poll checks this deadline; no retry timer is needed.
     * A streak involving transport failures still needs a successful hello. */
    resumeCaptureIfDue() {
        if (this.capturePaused && this.captureResumeAt !== null && this.clock.now() >= this.captureResumeAt)
            this.recordSuccess();
    }
    recordSuccess() {
        this.failures = 0;
        this.captureTransportFailure = false;
        this.captureResumeAt = null;
        if (this.capturePaused) {
            this.capturePaused = false;
            this.emit({ type: 'capture-resumed' });
        }
    }
    get consecutiveFailures() { return this.failures; }
    disable() {
        this.disabled = true;
        this.clearHeartbeat();
        this.clearReconnect();
        this.rejectAllPending(new TransportError('disabled'));
        this.state = 'Disconnected';
    }
    clearHeartbeat() { if (this.heartbeatTimer !== null) {
        this.clock.clearTimeout(this.heartbeatTimer);
        this.heartbeatTimer = null;
    } }
    clearReconnect() { if (this.reconnectTimer !== null) {
        this.clock.clearTimeout(this.reconnectTimer);
        this.reconnectTimer = null;
    } }
}
/** Deterministic clock for tests. */
export class FakeClock {
    t = 0;
    next = 1;
    timers = new Map();
    now() { return this.t; }
    setTimeout(fn, ms) { const id = this.next++; this.timers.set(id, { at: this.t + ms, fn }); return id; }
    clearTimeout(h) { this.timers.delete(h); }
    advance(ms) {
        const end = this.t + ms;
        for (;;) {
            let best = null;
            for (const e of this.timers)
                if (e[1].at <= end && (!best || e[1].at < best[1].at))
                    best = e;
            if (!best)
                break;
            this.timers.delete(best[0]);
            this.t = best[1].at;
            best[1].fn();
        }
        this.t = end;
    }
    get pendingTimers() { return this.timers.size; }
}
