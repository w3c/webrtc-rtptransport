# RTCTransport Explainer

## Problem and Motivation

Real-time communications and streaming technologies are converging within
ultra low latency use cases such as augmented reality/virtual reality,
game streaming or live streaming with fanout. These use cases may involve
peer-to-peer interactions traversing Network Address Translators (NATs)
so that they cannot be addressed solely with client/server APIs. 
For example, streaming a game from a console to a mobile device
or a live streaming application supporting peer-to-peer fanout to
improve scalability.

For these applications, today's WebRTC APIs may not be sufficient, due to: 

- Lack of support for custom metadata. In AR/VR applications, the metadata
can be large enough to require custom packetization and rate control. 

- Lack of codec support. For music, the AAC codec is popular,
but it is not supported in WebRTC implementations. However,
[AAC](https://www.w3.org/TR/webcodecs-aac-codec-registration/) is supported in WebCodecs.

- Lack of custom rate control. While WebRTC's built-in rate control is
general purpose, it does not allow for rapid response to changes in bandwidth,
as is possible with [per-frame QP rate control in WebCodecs](https://docs.google.com/presentation/d/1FpCAlxvRuC0e52JrthMkx-ILklB5eHszbk8D3FIuSZ0/edit#slide=id.g2452ff65d17_0_1).

- Inability to support custom RTCP messages. WebRTC implementations today do
not support feedback messages such as [LRR](https://datatracker.ietf.org/doc/html/draft-ietf-avtext-lrr/), [RPSI](https://datatracker.ietf.org/doc/html/rfc4585#page-39) or [SLI](https://datatracker.ietf.org/doc/html/rfc4585#page-37), or extended statistics as provided by RTCP-XR. 
 
Native applications can use raw UDP sockets, but those are not available on the
web because they lack encryption, congestion control, and a mechanism for
consent to send (to prevent DDoS attacks).

To enable new use cases, this document proposes an API to
send and receive packets with encryption and customizable congestion control. 

## Goals

The RTCTransport API enables web applications to support: 

- Custom payloads (such as ML-based audio codecs)
- Custom packetization
- Custom FEC 
- Custom RTX
- Custom jitter buffers
- Custom bandwidth estimation
- Custom rate control
- Custom bitrate allocation
- Packet forwarding

## Non-goals

This is not [UDP Socket API](https://www.w3.org/TR/raw-sockets/).  We must have
consent, encryption, and congestion control.

## Key use-cases

RTCTransport enables these use cases by enabling applications to:

- Encode with a custom (WASM) codec or WebCodecs, and then packetize and send
- Receive packets, sends custom NACKs, receive those, and send custom retransmissions (RTX)
- Receive packets, put them in a custom jitter buffer, and then decode them using a custom codec (WASM) or WebCodecs
- Receive packets, send custom feedback, receive custom feedback, be notified of built-in feedback, use that information to calculate a bandwidth estimate, and use that estimate to set bitrates of encoders
- Forward packets from one RTCTransport to another, with full control over the entire packet (modulo encryption/CC exceptions)
- Improve connectivity for users by using knowledge of the exact usage scenario to better evaluate trade-offs and manage the network connection actively.


## Extended use cases

This enables the following WebRTC Extended Use Cases: 

- [Section 2.3](https://www.w3.org/TR/webrtc-nv-use-cases/#videoconferencing*): Video Conferencing with a Central Server
- [Section 3.2.1](https://www.w3.org/TR/webrtc-nv-use-cases/#game-streaming): Game streaming
- [Section 3.2.2](https://www.w3.org/TR/webrtc-nv-use-cases/#auction): Low latency Broadcast with Fanout
- [Section 3.5](https://www.w3.org/TR/webrtc-nv-use-cases/#vr*): Virtual Reality Gaming

## API requirements

Enable applications to:

- Establish encrypted peer-to-peer connections
- Send and receive packets over those connections
- Efficient control of when packets are sent and injection of additonal padding packets, in order to do custom pacing and probing.
- Have as much information about packets as possible (times, sizes, ECN bits, etc)
to do custom congestion control.
- Do batch processing to run much less often than per-packet, to reduce overheads in high bandwidth situations, where packets are sent and received thousands of times per second.

Complexities of sending and receiving packets other than these requirements are still handled by the User Agent, such
as encryption.

## Examples

### Example 1a: Send packets (async style)

```javascript

const certificate = await RTCPeerConnection.generateCertificate({
  name: "ECDSA",
  namedCurve: "P-256",
});
const transport = new RtcTransport({
  name: "ExampleRtc",
  transportControllerType: "automaticIceController",
  certificates: [certificate],
});
transport.setFormat("ICE-DTLS/V0");

const localFingerprints = certificate.getFingerprints();
const firstLocalCandidate = await new Promise((resolve) => {
  transport.networkRouteController.oncandidategathered = (event) => resolve(event.candidate);
});

// For brevity, this signals only the first local candidate. Example 1b shows
// how to trickle all candidates.
const [remoteFingerprints, remoteCandidates] = doSignaling(localFingerprints, [firstLocalCandidate]);

transport.setRemoteFingerprints(remoteFingerprints);
transport.networkRouteController.setRemoteCandidates(remoteCandidates);

const firstNetworkRoute = await new Promise((resolve) => {
  transport.networkRouteController.oncandidatepairupdated = (event) => resolve(event.candidatePair);
});

const encrypted = await transport.establishEncryption(firstNetworkRoute);
if (encrypted) {
    const now = performance.now();
    transport.sendPackets(
    [
        { id: 1, data: new Uint8Array([0x01, 0x02, 0x03]).buffer, sendTime: now },
        { id: 2, data: new Uint8Array([0x04, 0x05, 0x06]).buffer, sendTime: now },
    ],
    firstNetworkRoute,
    );
}

```

### Example 1b: Send packets (callback style, trickle ICE)

```javascript
// `signaling` is an application-defined channel to the remote peer, for
// example a WebSocket that carries JSON messages.
const signaling = new Signaling("wss://example.com/rtctransport");

RTCPeerConnection.generateCertificate({
  name: "ECDSA",
  namedCurve: "P-256",
}).then((certificate) => {
  const transport = new RtcTransport({
    name: "ExampleRtc",
    transportControllerType: "automaticIceController",
    certificates: [certificate],
  });
  transport.setFormat("ICE-DTLS/V0");
  const controller = transport.networkRouteController;

  signaling.send({ fingerprints: certificate.getFingerprints() });

  // Trickle ICE: signal each local candidate as soon as it is gathered...
  controller.oncandidategathered = ({ candidate }) => {
    const { ufrag, pwd, address, port, type } = candidate;
    signaling.send({ candidate: { ufrag, pwd, address, port, type } });
  };

  // ...and add remote candidates as they arrive. setRemoteCandidates()
  // replaces the whole list, so pass every candidate received so far.
  const remoteCandidates = [];
  signaling.onmessage = (message) => {
    if (message.fingerprints) {
      transport.setRemoteFingerprints(message.fingerprints);
    }
    if (message.candidate) {
      remoteCandidates.push(message.candidate);
      controller.setRemoteCandidates(remoteCandidates);
    }
  };

  const pending = [
    new Uint8Array([0x01, 0x02, 0x03]).buffer,
    new Uint8Array([0x04, 0x05, 0x06]).buffer,
  ];
  let route = null;
  let encrypted = false;
  let encrypting = false;
  let nextId = 1;

  function sendPending() {
    if (!encrypted || !route || pending.length == 0) {
      return;
    }
    // Packets with a send time of "now" are sent as soon as possible. See
    // Example 7 for spreading packets out over time.
    const now = performance.now();
    const packets = pending.map((data) => ({ id: nextId++, data, sendTime: now }));
    pending.length = 0;
    transport.sendPackets(packets, route);
  }

  // Always send on the most recently selected route.
  controller.oncandidatepairupdated = ({ candidatePair }) => {
    route = candidatePair;
    if (encrypted || encrypting) {
      sendPending();
      return;
    }
    encrypting = true;
    transport.establishEncryption(route).then((result) => {
      encrypting = false;
      encrypted = result;
      // If this failed (for example because the route was not writable yet),
      // the next candidatepairupdated event tries again.
      sendPending();
    });
  };
});
```

The remaining examples build on Example 1. They assume a connected
`transport`, its selected `route`, and these helpers, which give every
packet a 1-byte type and a 2-byte application sequence number. Application
sequence numbers are separate from the transport packet `id`, which must
increase with every call to `sendPackets()`, including for retransmissions.

```javascript
const MEDIA = 0, NACK = 1, RTX = 2, FEC = 3, PADDING = 4;
const HEADER_SIZE = 3;

let nextPacketId = 1;

function makePacket(type, sequenceNumber, payload) {
  const bytes = new Uint8Array(HEADER_SIZE + payload.byteLength);
  bytes[0] = type;
  new DataView(bytes.buffer).setUint16(1, sequenceNumber);
  bytes.set(payload, HEADER_SIZE);
  return bytes;
}

function parsePacket(data) {
  const view = new DataView(data);
  return {
    type: view.getUint8(0),
    sequenceNumber: view.getUint16(1),
    payload: new Uint8Array(data, HEADER_SIZE),
  };
}

function send(bytes, sendTime = performance.now()) {
  const id = nextPacketId++;
  transport.sendPackets([{ id, data: bytes.buffer, sendTime }], route);
  return id;
}
```

### Example 2: Receive packets

```javascript
// Packets are delivered in batches. The event fires once, and then not again
// until getReceivedPacket() has been called.
transport.onpendingpacketsreceived = () => {
  for (const packet of transport.getReceivedPacket()) {
    const { type, sequenceNumber, payload } = parsePacket(packet.data);
    if (type != MEDIA) {
      continue;
    }
    // ECN marks are a congestion signal. Report them to the sender in
    // application feedback if the sender uses them (see Example 6).
    if (packet.ecnMarking == "experienced-congestion") {
      congestionMarksSinceLastReport++;
    }
    // The peer may switch routes. Reply on the route that packets arrive on.
    route = packet.networkRoute;
    jitterBuffer.insert(sequenceNumber, packet.receiveTime, payload);
  }
};

let congestionMarksSinceLastReport = 0;

// A minimal jitter buffer that releases payloads in sequence-number order
// after a fixed playout delay.
const jitterBuffer = {
  delayMs: 40,
  packets: new Map(),
  nextSequenceNumber: null,
  insert(sequenceNumber, receiveTime, payload) {
    this.nextSequenceNumber ??= sequenceNumber;
    this.packets.set(sequenceNumber, { playoutTime: receiveTime + this.delayMs, payload });
  },
  // Call from a timer or the render loop.
  pop(now) {
    // Give up on a missing packet once a later packet is due.
    while (this.nextSequenceNumber != null && !this.packets.has(this.nextSequenceNumber)) {
      const due = [...this.packets.values()].some((p) => p.playoutTime <= now);
      if (!due) return null;
      this.nextSequenceNumber = (this.nextSequenceNumber + 1) & 0xffff;
    }
    const entry = this.packets.get(this.nextSequenceNumber);
    if (!entry || entry.playoutTime > now) return null;
    this.packets.delete(this.nextSequenceNumber);
    this.nextSequenceNumber = (this.nextSequenceNumber + 1) & 0xffff;
    return entry.payload;
  },
};
```

### Example 3: Send custom NACK and RTX (not RTP/RTCP)

```javascript
// Sender: remember recently sent media packets, and retransmit them when the
// receiver asks for them.
const HISTORY_SIZE = 1024;
const history = new Map(); // sequence number -> payload
let nextSequenceNumber = 0;

function sendMedia(payload) {
  const sequenceNumber = nextSequenceNumber;
  nextSequenceNumber = (nextSequenceNumber + 1) & 0xffff;
  history.set(sequenceNumber, payload);
  if (history.size > HISTORY_SIZE) {
    history.delete(history.keys().next().value);
  }
  send(makePacket(MEDIA, sequenceNumber, payload));
}

function onNack(payload) {
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  for (let i = 0; i + 2 <= payload.byteLength; i += 2) {
    const sequenceNumber = view.getUint16(i);
    const original = history.get(sequenceNumber);
    if (original) {
      // An RTX packet carries the original sequence number but gets a new
      // transport packet id.
      send(makePacket(RTX, sequenceNumber, original));
    }
  }
}

// Receiver: detect gaps, wait briefly for reordered packets, then NACK.
const REORDER_GRACE_MS = 20;
const MAX_NACKS_PER_PACKET = 3;
const missing = new Map(); // sequence number -> { firstMissedAt, nacks }
const delivered = new Set();
let highestSequenceNumber = null;

function onMediaOrRtx(type, sequenceNumber, payload, now) {
  if (delivered.has(sequenceNumber)) {
    return; // Duplicate, for example an RTX that raced the original.
  }
  delivered.add(sequenceNumber);
  if (delivered.size > HISTORY_SIZE) {
    delivered.delete(delivered.values().next().value);
  }
  missing.delete(sequenceNumber);
  if (highestSequenceNumber === null) {
    highestSequenceNumber = sequenceNumber;
  }
  const ahead = (sequenceNumber - highestSequenceNumber) & 0xffff;
  if (type == MEDIA && ahead > 0 && ahead < 0x8000) {
    for (let s = (highestSequenceNumber + 1) & 0xffff; s != sequenceNumber; s = (s + 1) & 0xffff) {
      missing.set(s, { firstMissedAt: now, nacks: 0 });
    }
    highestSequenceNumber = sequenceNumber;
  }
  jitterBuffer.insert(sequenceNumber, now, payload);
}

function sendNacks(now) {
  const toRequest = [];
  for (const [sequenceNumber, state] of missing) {
    if (now - state.firstMissedAt < REORDER_GRACE_MS * (state.nacks + 1)) continue;
    if (state.nacks == MAX_NACKS_PER_PACKET) {
      missing.delete(sequenceNumber); // Give up; the jitter buffer skips it.
      continue;
    }
    state.nacks++;
    toRequest.push(sequenceNumber);
  }
  if (toRequest.length > 0) {
    const payload = new Uint8Array(toRequest.length * 2);
    const view = new DataView(payload.buffer);
    toRequest.forEach((s, i) => view.setUint16(i * 2, s));
    send(makePacket(NACK, 0, payload));
  }
}

transport.onpendingpacketsreceived = () => {
  for (const packet of transport.getReceivedPacket()) {
    const { type, sequenceNumber, payload } = parsePacket(packet.data);
    if (type == NACK) {
      onNack(payload);
    } else if (type == MEDIA || type == RTX) {
      onMediaOrRtx(type, sequenceNumber, payload, packet.receiveTime);
    }
  }
  sendNacks(performance.now());
};
```

### Example 4: Send custom FEC

```javascript
// Sender: after every group of 4 media packets, send one parity packet that
// is the XOR of the group. The receiver can rebuild any one lost packet of
// the group. Parity packets use bandwidth too, so include them in the rate
// that the bandwidth estimator allows (see Example 6).
const GROUP_SIZE = 4;
let group = []; // { sequenceNumber, payload }

function xorInto(parity, payload) {
  // Each protected item is a 2-byte length followed by the payload, so that
  // payloads of different sizes can be recovered.
  parity[0] ^= payload.byteLength >> 8;
  parity[1] ^= payload.byteLength & 0xff;
  for (let i = 0; i < payload.byteLength; i++) {
    parity[i + 2] ^= payload[i];
  }
}

function sendMediaWithFec(payload) {
  const sequenceNumber = nextSequenceNumber;
  sendMedia(payload); // From Example 3.
  group.push({ sequenceNumber, payload });
  if (group.length == GROUP_SIZE) {
    const maxLength = Math.max(...group.map((p) => p.payload.byteLength));
    const parity = new Uint8Array(2 + maxLength);
    group.forEach((p) => xorInto(parity, p.payload));
    // The FEC header's sequence number is the first protected packet.
    send(makePacket(FEC, group[0].sequenceNumber, parity));
    group = [];
  }
}

// Receiver: keep recent media payloads and parity packets, and recover a
// packet when exactly one packet of a group is missing.
const recentPayloads = new Map(); // sequence number -> payload
const parityByFirstSequenceNumber = new Map();

function tryRecover(firstSequenceNumber) {
  const parity = parityByFirstSequenceNumber.get(firstSequenceNumber);
  if (!parity) return;
  const sequenceNumbers = [...Array(GROUP_SIZE).keys()].map((i) => (firstSequenceNumber + i) & 0xffff);
  const lost = sequenceNumbers.filter((s) => !recentPayloads.has(s));
  if (lost.length != 1) return;
  const recovered = parity.slice();
  sequenceNumbers.filter((s) => s != lost[0]).forEach((s) => xorInto(recovered, recentPayloads.get(s)));
  const length = (recovered[0] << 8) | recovered[1];
  parityByFirstSequenceNumber.delete(firstSequenceNumber);
  onReceivedMedia(lost[0], recovered.subarray(2, 2 + length));
}

function onReceivedMedia(sequenceNumber, payload) {
  recentPayloads.set(sequenceNumber, payload);
  if (recentPayloads.size > 256) {
    recentPayloads.delete(recentPayloads.keys().next().value);
  }
  jitterBuffer.insert(sequenceNumber, performance.now(), payload);
}

transport.onpendingpacketsreceived = () => {
  for (const packet of transport.getReceivedPacket()) {
    const { type, sequenceNumber, payload } = parsePacket(packet.data);
    if (type == MEDIA) {
      onReceivedMedia(sequenceNumber, payload);
      // This packet may complete a group whose parity arrived earlier.
      for (const first of parityByFirstSequenceNumber.keys()) {
        if (((sequenceNumber - first) & 0xffff) < GROUP_SIZE) tryRecover(first);
      }
    } else if (type == FEC) {
      parityByFirstSequenceNumber.set(sequenceNumber, payload.slice());
      tryRecover(sequenceNumber);
    }
  }
};
```

### Example 5: Encode, packetize, and send using WebCodecs

```javascript
// Sender: encode camera frames, split each encoded frame into packets that
// fit the route, and send them.
const MAX_PAYLOAD_SIZE = 1100; // Must fit the path MTU after all overheads.
const FRAGMENT_HEADER_SIZE = 17;
let frameId = 0;

function packetizeAndSend(chunk) {
  const frame = new Uint8Array(chunk.byteLength);
  chunk.copyTo(frame);
  const fragmentSize = MAX_PAYLOAD_SIZE - HEADER_SIZE - FRAGMENT_HEADER_SIZE;
  const fragmentCount = Math.max(1, Math.ceil(frame.byteLength / fragmentSize));
  for (let i = 0; i < fragmentCount; i++) {
    const fragment = frame.subarray(i * fragmentSize, (i + 1) * fragmentSize);
    const payload = new Uint8Array(FRAGMENT_HEADER_SIZE + fragment.byteLength);
    const view = new DataView(payload.buffer);
    view.setUint32(0, frameId);
    view.setUint16(4, i);
    view.setUint16(6, fragmentCount);
    view.setUint8(8, chunk.type == "key" ? 1 : 0);
    view.setFloat64(9, chunk.timestamp);
    payload.set(fragment, FRAGMENT_HEADER_SIZE);
    sendMedia(payload); // From Example 3, so lost fragments can be NACKed.
  }
  frameId++;
}

const encoderConfig = {
  codec: "vp8",
  width: 1280,
  height: 720,
  bitrate: 1_000_000,
  framerate: 30,
  latencyMode: "realtime",
};
const encoder = new VideoEncoder({
  output: packetizeAndSend,
  error: (e) => console.error(e),
});
encoder.configure(encoderConfig);

const stream = await navigator.mediaDevices.getUserMedia({ video: true });
const reader = new MediaStreamTrackProcessor({ track: stream.getVideoTracks()[0] }).readable.getReader();
let framesEncoded = 0;
while (true) {
  const { value: videoFrame, done } = await reader.read();
  if (done) break;
  encoder.encode(videoFrame, { keyFrame: framesEncoded++ % 300 == 0 });
  videoFrame.close();
}

// Receiver: reassemble fragments into encoded frames and decode them.
const decoder = new VideoDecoder({
  output: (videoFrame) => {
    renderer.draw(videoFrame);
    videoFrame.close();
  },
  error: (e) => console.error(e),
});
decoder.configure({ codec: "vp8" });

const partialFrames = new Map(); // frame id -> { fragments, received, ... }

function onFragment(payload) {
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  const id = view.getUint32(0);
  const index = view.getUint16(4);
  const count = view.getUint16(6);
  let frame = partialFrames.get(id);
  if (!frame) {
    frame = {
      fragments: new Array(count),
      received: 0,
      key: view.getUint8(8) == 1,
      timestamp: view.getFloat64(9),
    };
    partialFrames.set(id, frame);
  }
  if (frame.fragments[index]) return;
  frame.fragments[index] = payload.subarray(FRAGMENT_HEADER_SIZE);
  if (++frame.received < count) return;

  partialFrames.delete(id);
  const data = new Uint8Array(frame.fragments.reduce((n, f) => n + f.byteLength, 0));
  let offset = 0;
  for (const fragment of frame.fragments) {
    data.set(fragment, offset);
    offset += fragment.byteLength;
  }
  decoder.decode(new EncodedVideoChunk({
    type: frame.key ? "key" : "delta",
    timestamp: frame.timestamp,
    data,
  }));
}
// Call onFragment() for each MEDIA or RTX payload, for example from
// onMediaOrRtx() in Example 3 instead of inserting into the jitter buffer.
// A real application also drops incomplete frames after a timeout and asks
// for a key frame when a frame cannot be completed.
```

### Example 6: Implement bandwidth estimation, bitrate allocation, and encoder rate control

```javascript
// Read the remote peer's feedback about our packets into reusable arrays.
const CAPACITY = 512;
const feedback = {
  id: new BigInt64Array(CAPACITY),
  received: new Uint8Array(CAPACITY),
  sendTime: new Float64Array(CAPACITY),
  packetSizeBytes: new Uint32Array(CAPACITY),
  remoteReceiveTime: new Float64Array(CAPACITY),
  ecn: new Uint8Array(CAPACITY),
};
const CE = 3;

// A simple estimator that combines delivery rate, queuing delay, loss, and
// ECN congestion marks. It is meant to show how the API is used, not to be
// a production congestion controller.
const estimator = {
  targetBps: 300_000,
  minOneWayDelay: Infinity,
  windowStart: null,
  ackedBytes: 0,
  sent: 0,
  lost: 0,
  congestionMarks: 0,
  maxQueuingDelay: 0,

  onPacketFeedback(received, sendTime, size, remoteReceiveTime, ecn) {
    this.windowStart ??= sendTime;
    this.sent++;
    if (!received) {
      this.lost++;
      return;
    }
    this.ackedBytes += size;
    if (ecn == CE) this.congestionMarks++;
    // The remote clock has an unknown offset, so compare each one-way delay
    // with the smallest one seen: the difference is queuing delay.
    const oneWayDelay = remoteReceiveTime - sendTime;
    this.minOneWayDelay = Math.min(this.minOneWayDelay, oneWayDelay);
    this.maxQueuingDelay = Math.max(this.maxQueuingDelay, oneWayDelay - this.minOneWayDelay);
  },

  update(now) {
    if (this.windowStart === null || now - this.windowStart < 100) return this.targetBps;
    const elapsedMs = now - this.windowStart;
    const deliveryBps = (this.ackedBytes * 8 * 1000) / elapsedMs;
    const lossRate = this.lost / this.sent;
    if (this.maxQueuingDelay > 30 || lossRate > 0.1 || this.congestionMarks > 0) {
      this.targetBps = Math.max(50_000, 0.85 * Math.min(this.targetBps, deliveryBps));
    } else if (this.maxQueuingDelay < 10) {
      this.targetBps = Math.min(this.targetBps * 1.08, 1.5 * deliveryBps + 100_000);
    }
    Object.assign(this, { windowStart: null, ackedBytes: 0, sent: 0, lost: 0, congestionMarks: 0, maxQueuingDelay: 0 });
    return this.targetBps;
  },

  // A packet blocked by the circuit breaker means the rate was far too high.
  onCircuitBreaker() {
    this.targetBps = Math.max(50_000, this.targetBps / 2);
  },
};

transport.onpendingfeedback = () => {
  let count;
  do {
    count = transport.readFeedbackInto(feedback);
    for (let i = 0; i < count; i++) {
      estimator.onPacketFeedback(
        feedback.received[i] == 1,
        feedback.sendTime[i],
        feedback.packetSizeBytes[i],
        feedback.remoteReceiveTime[i],
        feedback.ecn[i],
      );
    }
  } while (count == CAPACITY);
  allocate(estimator.update(performance.now()));
};

transport.onpendingpacketssentinfo = () => {
  for (const info of transport.getPacketSentInfo()) {
    if (info.status == "circuit-breaker-active") {
      estimator.onCircuitBreaker();
      allocate(estimator.targetBps);
    }
  }
};

// Split the estimate between audio, FEC, and video, and apply it to the
// encoders. `encoder` and `encoderConfig` are from Example 5, and `pacer` is
// from Example 7.
const AUDIO_BPS = 64_000;
const FEC_SHARE = 0.1;

function allocate(totalBps) {
  const videoAndFecBps = Math.max(0, totalBps - AUDIO_BPS);
  const videoBps = Math.max(100_000, Math.round(videoAndFecBps * (1 - FEC_SHARE)));
  // Reconfiguring an encoder is not free; only do it for real changes.
  if (Math.abs(videoBps - encoderConfig.bitrate) > 0.1 * encoderConfig.bitrate) {
    encoderConfig.bitrate = videoBps;
    encoder.configure(encoderConfig);
  }
  // Let the pacer send somewhat faster than the encoders, so that key frames
  // don't wait long in the queue.
  pacer.rateBps = 1.25 * totalBps;
}
```

### Example 7: Send using specific send times (pacing)

```javascript
// Instead of sending each packet immediately, give each packet a send time
// that spreads packets out at the pacing rate. The transport puts each
// packet on the wire at its send time, so the application only needs to wake
// up every few tens of milliseconds, not once per packet. Send times may be
// at most 100 ms in the future, and must never decrease.
const pacer = {
  rateBps: 1_000_000,
  queue: [],
  nextSendTime: 0,
  probeUntil: 0,
  probeRateBps: 0,
  // How far ahead to schedule. Shorter horizons react faster to rate
  // changes; longer ones need fewer wake-ups.
  horizonMs: 40,

  enqueue(bytes) {
    this.queue.push(bytes);
  },

  // Temporarily send padding so that the total rate reaches `rateBps`, to
  // test whether the network can carry it before the encoder uses it.
  probe(rateBps, durationMs) {
    this.probeRateBps = rateBps;
    this.probeUntil = performance.now() + durationMs;
  },

  tick() {
    const now = performance.now();
    this.nextSendTime = Math.max(this.nextSendTime, now);
    const packets = [];
    const probing = now < this.probeUntil;
    const rateBps = probing ? Math.max(this.rateBps, this.probeRateBps) : this.rateBps;
    while (this.nextSendTime < now + this.horizonMs) {
      let bytes = this.queue.shift();
      if (!bytes) {
        if (!probing) break;
        bytes = makePacket(PADDING, 0, new Uint8Array(1000));
      }
      packets.push({ id: nextPacketId++, data: bytes.buffer, sendTime: this.nextSendTime });
      this.nextSendTime += (bytes.byteLength * 8 * 1000) / rateBps;
    }
    if (packets.length > 0) {
      transport.sendPackets(packets, route);
    }
    setTimeout(() => this.tick(), this.horizonMs / 2);
  },
};
pacer.tick();

// Compare the requested and actual send times to see how well pacing is
// working, and notice packets that could not be sent.
transport.onpendingpacketssentinfo = () => {
  for (const info of transport.getPacketSentInfo()) {
    if (info.status != "ok") {
      console.warn(`packet ${info.id} was not sent: ${info.status}`);
    }
  }
};

// To use the pacer, call pacer.enqueue(bytes) instead of send(bytes) in the
// examples above.
```
