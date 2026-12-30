package `is`.suo.impromptu

import java.util.ArrayDeque
import java.util.Locale
import java.util.UUID

/** Result of enqueueing a [NativeAction] into [NativeActionQueue]. */
internal data class EnqueueOutcome(
  val deliverNow: NativeAction?,
  val evictedShareIds: List<String>,
)

/**
 * Thread-safe bounded FIFO buffer for native actions awaiting WebView readiness.
 *
 * Each queued entry carries a unique `deliveryId` so restoring undelivered actions from
 * `savedInstanceState` after activity recreation or process death never duplicates an action that
 * is still queued or was already delivered.
 */
internal class NativeActionQueue(
  private val maxPending: Int = NativeIntakeConstants.MAX_PENDING_ACTIONS,
  private val maxRecentDelivered: Int = NativeIntakeConstants.MAX_RECENT_DELIVERED_IDS,
) {
  private data class Entry(val deliveryId: String, val action: NativeAction)

  private val pending = ArrayDeque<Entry>()
  private val recentDelivered = LinkedHashSet<String>()
  private var ready = false

  @Synchronized
  fun isReady(): Boolean = ready

  @Synchronized
  fun pendingCount(): Int = pending.size

  @Synchronized
  fun enqueue(
    action: NativeAction,
    deliveryId: String = UUID.randomUUID().toString().lowercase(Locale.ROOT),
  ): EnqueueOutcome {
    if (deliveryId in recentDelivered || pending.any { it.deliveryId == deliveryId }) {
      return EnqueueOutcome(deliverNow = null, evictedShareIds = emptyList())
    }
    if (action is NativeAction.Share &&
      pending.any { (it.action as? NativeAction.Share)?.id == action.id }
    ) {
      return EnqueueOutcome(deliverNow = null, evictedShareIds = emptyList())
    }
    if (ready) {
      recordDelivered(deliveryId)
      return EnqueueOutcome(deliverNow = action, evictedShareIds = emptyList())
    }
    val evicted = ArrayList<String>()
    while (pending.size >= maxPending) {
      val dropped = pending.removeFirst()
      recordDelivered(dropped.deliveryId)
      if (dropped.action is NativeAction.Share) {
        evicted.add(dropped.action.id)
      }
    }
    pending.addLast(Entry(deliveryId, action))
    return EnqueueOutcome(deliverNow = null, evictedShareIds = evicted)
  }

  /** Marks the WebView unready (on navigation start or detach) so new actions stay buffered. */
  @Synchronized
  fun markNotReady() {
    ready = false
  }

  /** Marks the WebView ready and drains all queued actions exactly once. */
  @Synchronized
  fun markReadyAndDrain(): List<NativeAction> {
    ready = true
    return drainLocked()
  }

  /** Drains and returns all queued actions without altering readiness. */
  @Synchronized
  fun drain(): List<NativeAction> = drainLocked()

  /** Re-queues actions at the front when a WebView detached before JS evaluation could run. */
  @Synchronized
  fun requeueUndelivered(actions: List<NativeAction>) {
    if (actions.isEmpty()) return
    ready = false
    for (i in actions.indices.reversed()) {
      if (pending.size >= maxPending) break
      val action = actions[i]
      if (action is NativeAction.Share &&
        pending.any { (it.action as? NativeAction.Share)?.id == action.id }
      ) {
        continue
      }
      pending.addFirst(Entry(UUID.randomUUID().toString().lowercase(Locale.ROOT), action))
    }
  }

  /**
   * Serializes strictly undelivered actions for `Activity.onSaveInstanceState`, capped at 256 KiB
   * total UTF-8 so the saved Bundle stays well under Android's Binder transaction limit.
   */
  @Synchronized
  fun snapshotUndeliveredJson(maxTotalBytes: Int = MAX_SNAPSHOT_BYTES): ArrayList<String> {
    val out = ArrayList<String>(pending.size)
    var usedBytes = 0
    for (entry in pending) {
      val wrapped =
        JsonValue.Obj(
          linkedMapOf(
            "deliveryId" to JsonValue.Str(entry.deliveryId),
            "action" to entry.action.toJson(),
          )
        )
      val encoded = StrictJson.encode(wrapped)
      val byteLen = encoded.toByteArray(Charsets.UTF_8).size
      if (usedBytes + byteLen > maxTotalBytes) break
      usedBytes += byteLen
      out.add(encoded)
    }
    return out
  }

  /** Restores undelivered actions saved prior to recreation, skipping already-seen entries. */
  @Synchronized
  fun restoreUndeliveredJson(serialized: List<String>?): List<String> {
    if (serialized.isNullOrEmpty()) return emptyList()
    val evicted = ArrayList<String>()
    for (raw in serialized.take(maxPending)) {
      val obj =
        try {
          StrictJson.parse(raw, maxBytes = MAX_SNAPSHOT_BYTES) as? JsonValue.Obj
        } catch (_: JsonParseException) {
          null
        } ?: continue
      val deliveryId = (obj["deliveryId"] as? JsonValue.Str)?.value ?: continue
      if (!IntentRouter.isValidShareId(deliveryId)) continue
      val actionVal = obj["action"] ?: continue
      val action = NativeAction.fromJson(actionVal) ?: continue
      if (deliveryId in recentDelivered || pending.any { it.deliveryId == deliveryId }) continue
      if (action is NativeAction.Share &&
        pending.any { (it.action as? NativeAction.Share)?.id == action.id }
      ) {
        continue
      }
      while (pending.size >= maxPending) {
        val dropped = pending.removeFirst()
        recordDelivered(dropped.deliveryId)
        if (dropped.action is NativeAction.Share) {
          evicted.add(dropped.action.id)
        }
      }
      pending.addLast(Entry(deliveryId, action))
    }
    return evicted
  }

  private fun drainLocked(): List<NativeAction> {
    if (pending.isEmpty()) return emptyList()
    val out = ArrayList<NativeAction>(pending.size)
    while (pending.isNotEmpty()) {
      val entry = pending.removeFirst()
      recordDelivered(entry.deliveryId)
      out.add(entry.action)
    }
    return out
  }

  private fun recordDelivered(deliveryId: String) {
    recentDelivered.add(deliveryId)
    while (recentDelivered.size > maxRecentDelivered) {
      val it = recentDelivered.iterator()
      it.next()
      it.remove()
    }
  }

  companion object {
    const val MAX_SNAPSHOT_BYTES = 256 * 1024

    /** Builds the JS snippet delivering [action] into the canonical buffered web contract. */
    fun buildDispatchScript(action: NativeAction): String {
      val encoded = StrictJson.encode(action.toJson(), escapeForJs = true)
      return "(function(p){" +
        "if(window.top!==window){return;}" +
        "if(!Array.isArray(window.__impPendingNativeActions)){" +
        "window.__impPendingNativeActions=[];}" +
        "window.__impPendingNativeActions.push(p);" +
        "if(typeof window.__impDispatchNativeAction==='function'){" +
        "try{window.__impDispatchNativeAction(p);}catch(_){}}" +
        "try{window.dispatchEvent(new CustomEvent('${NativeIntakeConstants.BRIDGE_EVENT_NAME}',{detail:p}));}catch(_){}" +
        "})($encoded);"
    }

    /**
     * Document-start script wrapping the origin-bound `WebMessageListener` transport into the
     * frozen `window.ImpNativeIntake` Promise API shared 1:1 with iOS.
     */
    val BOOTSTRAP_SCRIPT: String =
      """
      (function() {
        'use strict';
        if (window.top !== window) return;
        if (!Array.isArray(window.__impPendingNativeActions)) {
          window.__impPendingNativeActions = [];
        }
        if (window.ImpNativeIntake) return;
        const transport = window.__impNativeIntake;
        if (!transport || typeof transport.postMessage !== 'function' || typeof transport.addEventListener !== 'function') {
          return;
        }
        try { delete window.__impNativeIntake; } catch (_) {}

        let nextSeq = 1;
        const pending = new Map();

        function makeError(code, message) {
          const err = new Error(typeof message === 'string' && message ? message : 'Bridge error.');
          err.code = typeof code === 'string' && code ? code : 'bridge_error';
          return err;
        }

        function settle(id, ok, payload) {
          const entry = pending.get(id);
          if (!entry) return;
          pending.delete(id);
          clearTimeout(entry.timer);
          if (ok) {
            entry.resolve(payload);
          } else {
            entry.reject(payload);
          }
        }

        transport.addEventListener('message', function(event) {
          if (!event || typeof event.data !== 'string') return;
          let msg;
          try {
            msg = JSON.parse(event.data);
          } catch (_) {
            return;
          }
          if (!msg || typeof msg !== 'object' || msg.v !== 1 || typeof msg.id !== 'string') return;
          if (msg.ok === true) {
            settle(msg.id, true, msg.result);
          } else {
            const errObj = msg.error && typeof msg.error === 'object' ? msg.error : {};
            settle(msg.id, false, makeError(errObj.code, errObj.message));
          }
        });

        function call(op, args, timeoutMs) {
          return new Promise(function(resolve, reject) {
            const id = 'imp-' + (nextSeq++);
            let encoded;
            try {
              encoded = JSON.stringify({ v: 1, id: id, op: op, args: args });
            } catch (_) {
              reject(makeError('invalid_envelope', 'Failed to encode bridge request.'));
              return;
            }
            const timer = setTimeout(function() {
              settle(id, false, makeError('timeout', 'ImpNativeIntake request timed out.'));
            }, timeoutMs || 30000);
            pending.set(id, { resolve: resolve, reject: reject, timer: timer });
            try {
              transport.postMessage(encoded);
            } catch (_) {
              settle(id, false, makeError('bridge_error', 'Failed to send bridge request.'));
            }
          });
        }

        function spliceLocal() {
          if (!Array.isArray(window.__impPendingNativeActions)) return [];
          return window.__impPendingNativeActions.splice(0, window.__impPendingNativeActions.length);
        }

        const api = Object.freeze({
          ready: function() {
            return call('ready', {});
          },
          drainPending: async function() {
            const local = spliceLocal();
            let res;
            try {
              res = await call('drainPending', {});
            } catch (err) {
              if (local.length > 0) {
                if (!Array.isArray(window.__impPendingNativeActions)) {
                  window.__impPendingNativeActions = [];
                }
                window.__impPendingNativeActions.unshift.apply(window.__impPendingNativeActions, local);
              }
              throw err;
            }
            const late = spliceLocal();
            const remote = res && Array.isArray(res.actions) ? res.actions : [];
            const seenShares = new Set();
            const out = [];
            const combined = local.concat(late, remote);
            for (let i = 0; i < combined.length; i++) {
              const action = combined[i];
              if (action && action.type === 'share' && typeof action.id === 'string') {
                if (seenShares.has(action.id)) continue;
                seenShares.add(action.id);
              }
              out.push(action);
            }
            return { actions: out };
          },
          readShareItem: function(args) {
            if (!args || typeof args !== 'object' || Array.isArray(args)) {
              return Promise.reject(makeError('invalid_argument', 'readShareItem requires an object.'));
            }
            const payload = { id: args.id, path: args.path };
            if (args.offset !== undefined) payload.offset = args.offset;
            if (args.length !== undefined) payload.length = args.length;
            return call('readShareItem', payload);
          },
          clearShare: function(args) {
            if (!args || typeof args !== 'object' || Array.isArray(args)) {
              return Promise.reject(makeError('invalid_argument', 'clearShare requires an object.'));
            }
            return call('clearShare', { id: args.id });
          },
          checkMicrophonePermission: function() {
            return call('checkMicrophonePermission', {});
          },
          requestMicrophonePermission: function() {
            return call('requestMicrophonePermission', {}, 120000);
          }
        });

        Object.defineProperty(window, 'ImpNativeIntake', {
          value: api,
          writable: false,
          configurable: false,
          enumerable: true
        });
      })();
      """.trimIndent()
  }
}
