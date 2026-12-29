# Security questionnaire in advance of W3C review  - https://www.w3.org/TR/security-privacy-questionnaire/

This questionnaire covers the `RtcTransport` API defined in
[index.bs](index.bs) and described in the [explainer](explainer.md).
`RtcTransport` lets a web application send and receive its own datagrams
peer-to-peer over an ICE-established, DTLS-encrypted transport, with
application-supplied packetization, pacing and congestion control. The user
agent keeps control of consent, encryption, and a congestion circuit
breaker.

01.  What information might this feature expose to Web sites or other parties,
     and for what purposes is that exposure necessary?

    - Datagrams sent by the remote peer that the application connected to.
      This is the purpose of the API.
    - ICE candidates: local addresses and ports, server-reflexive (public)
      addresses learned from STUN, and relay addresses allocated on TURN
      servers. These are needed to establish peer-to-peer connectivity, and
      are the same kind of information that `RTCPeerConnection` exposes.
    - Per-packet timing and network signals: local send and receive times,
      arrival times reported by the remote peer, round-trip times from
      connectivity probes, ECN markings, and whether packets were lost. An
      application needs these to run its own bandwidth estimation and
      congestion control, which is a primary goal of the API.
    - A coarse network cost for each local candidate, so that applications
      can prefer cheaper networks (for example, Wi-Fi over cellular).
    - A single boolean that tells the application that the user agent's
      congestion circuit breaker is limiting the transport, and a
      per-packet status when a packet was not sent for that reason. The
      breaker's internal state, thresholds and numeric rate ceilings are not
      exposed (see question 17).

02.  Do features in your specification expose the minimum amount of information
     necessary to enable their intended uses?

    - Mostly, with some open work. ICE candidate exposure follows the same
      IP address handling rules as `RTCPeerConnection` ([RFC 8828]), in
      which host addresses are replaced with mDNS names unless the user has
      granted additional permission. Timing information is coarsened in the
      same way as other high-resolution timestamps ([HR-TIME]).
    - TURN usernames and credentials are passed to the user agent and are
      never returned to script. Gathering events identify a server only by
      its URL.
    - The circuit breaker deliberately exposes only one bit of state, rather
      than the rate it enforces, so that it cannot be used as an oracle.
    - Open question: whether the manual ICE controller, which lets the
      application choose candidate pairs and probe them directly, needs
      additional limits beyond those of the automatic controller (see
      question 11).

03.  How do the features in your specification deal with personal information,
     personally-identifiable information (PII), or information derived from
     them?

    - The API does not collect personal information itself. Network
      addresses can be personal information: a public address reveals
      approximate location and network operator, and a stable address can
      be used to recognize a user. Address exposure is limited as described
      in question 02, and is no greater than with `RTCPeerConnection`.
    - Application payloads may carry personal information, such as audio or
      video. They are encrypted on the wire between the two peers.

04.  How do the features in your specification deal with sensitive information?

    - TURN credentials are sensitive. They are often short-lived tokens
      issued for one user. The user agent uses them to authenticate to the
      TURN server and does not expose them again to script: they are not
      reflected on any object, and `IceCandidateGatheredEvent.source` only
      carries the server URL. This prevents leaks to other scripts in the
      same page, such as third-party libraries that observe gathering
      events.
    - The private keys of the DTLS certificates (`RTCCertificate`) are held
      by the user agent and are never exposed to script.
    - ICE username fragments and passwords are exchanged through the
      application's signaling, as with `RTCPeerConnection`. They protect
      against off-path connectivity check spoofing, not against the
      application itself.

05.  Do the features in your specification introduce new state for an origin
     that persists across browsing sessions?

    - The API itself introduces no persistent state. `RTCCertificate`
      objects can be stored by the application (for example in IndexedDB),
      exactly as with `RTCPeerConnection`.
    - The user agent's congestion circuit breaker keeps state per site and
      network interface that can outlive a single transport, so that a page
      cannot escape a limit by creating a new transport. This state is
      short-lived, is not observable beyond the single boolean described in
      question 01, and should be partitioned and cleared together with the
      site's other storage.

06.  Do the features in your specification expose information about the
     underlying platform to origins?

    - Yes, to a limited extent. Local candidates reveal how many network
      interfaces are in use and, through the network cost, their general
      type. Path MTU information (`maxPayloadSize`) and timing information
      can hint at the kind of network. The same information is available
      through `RTCPeerConnection`, and the same mitigations apply.

07.  Does this specification allow an origin to send data to the underlying
     platform?

    - The application sends datagrams to network peers through the user
      agent. The user agent builds every packet: the application controls
      only the encrypted payload, not IP or UDP headers, ports, or ECN bits.
    - Packets can be sent to a peer on the local network or on the same
      host, but only after that peer has answered authenticated ICE
      connectivity checks (see question 11).

08.  Do features in this specification enable access to device sensors?

    - No.

09.  What data do the features in this specification expose to an origin? Please
     also document what data is identical to data exposed by other features, in the
     same or different contexts.

    - Data sent by the remote peer. This is the same as with
      `RTCDataChannel` in unreliable mode.
    - ICE candidates and connectivity probe round-trip times. These are the
      same as with `RTCPeerConnection` and `RTCIceTransport`.
    - Per-packet send times, receive times, remote arrival times, loss, and
      ECN markings. `RTCPeerConnection` exposes aggregated versions of the
      same information through `getStats()`. `RtcTransport` exposes it per
      packet, coarsened like other high-resolution timestamps. Precise
      packet timing can in principle be used to measure network
      characteristics, but an application with a cooperating peer can
      measure the same things today with `RTCDataChannel` or WebTransport
      and its own timestamps.
    - Network errors, which are mostly opaque.

10.  Do features in this specification enable new script execution/loading
     mechanisms?

    - No.

11.  Do features in this specification allow an origin to access other devices?

    - Yes, other devices on the network, but only with their consent. A
      remote endpoint must answer ICE connectivity checks that are
      authenticated with credentials it supplied through the application's
      signaling before any application data is sent to it ([RFC 8445]).
      This prevents the API from being used to send data to devices that do
      not run a cooperating ICE implementation, such as printers or
      routers.
    - Consent is not only checked once. The user agent refreshes it with
      ICE consent freshness ([RFC 7675]), and stops sending on a route
      within 30 seconds of the remote endpoint no longer answering, for
      example because it closed the connection or because its address was
      reassigned to another host. Packets are never redirected to another
      route without the application choosing it.
    - Connectivity checks themselves are STUN packets sent to addresses the
      application chooses. With the manual ICE controller the application
      decides when to send them, so the user agent must pace them as ICE
      requires ([RFC 8445], section 14) and should block the same ports as
      fetch does. This is an open item for the specification.
    - Unlike the Direct Sockets API, `RtcTransport` cannot open
      unauthenticated or unencrypted connections, and cannot set arbitrary
      packet headers.

12.  Do features in this specification allow an origin some measure of control over
     a user agent's native UI?

    - No.

13.  What temporary identifiers do the features in this specification create or
     expose to the web?

    - ICE username fragments and passwords, generated randomly for each
      controller.
    - Local candidate addresses and ports. Host addresses are replaced with
      random mDNS names by default, as with `RTCPeerConnection`. Ports are
      allocated per transport.
    - DTLS certificate fingerprints. Certificates generated with
      `RTCPeerConnection.generateCertificate()` can be stored and reused by
      the application, and their fingerprints are then a stable identifier
      for that origin's use, exactly as with `RTCPeerConnection`.
    - Application-chosen packet ids, which are not visible outside the
      transport.

14.  How does this specification distinguish between behavior in first-party and
     third-party contexts?

    - The API is available only in secure contexts, and only in windows and
      dedicated workers. It does not currently define a separate policy for
      third-party contexts.
    - We expect to gate the API with a Permissions Policy feature so that
      embedders can control whether third-party iframes may use it, as is
      planned for other peer-to-peer capabilities.
    - The circuit breaker's state is keyed by site, so a third-party frame
      cannot escape the limits applied to its site by being embedded
      elsewhere, nor learn anything about the embedding site's traffic.

15.  How do the features in this specification work in the context of a browser’s
     Private Browsing or Incognito mode?

    - The feature does not interact with cookies, the HTTP cache, or HTTP
      authentication, so it works the same way in such a mode. As with
      `RTCPeerConnection`, user agents may apply stricter IP address
      handling (for example, always using relays or mDNS) in private modes.
      Circuit breaker state from a private session should not be shared
      with normal sessions, and is discarded when the private session ends.

16.  Does this specification have both "Security Considerations" and "Privacy
     Considerations" sections?

    - Yes. The "Security and Privacy Considerations" section of the
      specification covers network route exposure, the circuit breaker,
      encryption, consent, ICE server credentials, exposure to worker
      contexts, and buffer limits.

17.  Do features in your specification enable origins to downgrade default
     security protections?

    - No. The API is designed so that the protections that make
      `RTCPeerConnection` safe cannot be turned off:
      - **Encryption.** All application data is encrypted and authenticated
        with DTLS. There is no unencrypted mode, and the transport refuses
        to send until encryption is established with a certificate that
        matches the fingerprints the application supplied.
      - **Consent to receive.** Data is sent only to endpoints that answered
        authenticated ICE connectivity checks, and only while they keep
        answering consent freshness checks ([RFC 7675]). The application
        cannot disable or replace these checks, even with the manual ICE
        controller.
      - **Credential isolation.** TURN credentials and certificate private
        keys are never exposed to script.
      - **Timing.** Timestamps are coarsened in the same way as other
        high-resolution timestamps, depending on whether the context is
        cross-origin isolated.
    - One default does change, by design: the user agent's own congestion
      controller no longer decides the sending rate. The application does.
      Because an application's controller can be wrong or malicious, the
      user agent runs a congestion circuit breaker beneath it, following the
      principles of [RFC 2914] and [RFC 8085]:
      - It uses only information that the user agent measures or
        authenticates itself (its own send times and sizes, and feedback
        parsed from authenticated packets), never feedback interpreted by
        the application.
      - It is shared by all transports of a site on a network interface, so
        opening more transports does not multiply the rate a page can send.
      - It bounds how much can be sent without authenticated
        acknowledgements, so a page cannot flood an endpoint that does not
        answer, and limits the rate of a sender that does not respond to
        congestion. It does so by limiting the rate gradually, not by
        tearing down the connection, so that legitimate applications that
        briefly overshoot are not broken.
      - It does not reveal its internal state, thresholds, or the numeric
        rate it enforces. The application learns only that it is
        constrained. This prevents an attacker from probing for the highest
        rate that avoids the breaker.
    - Together with consent, this means that a malicious page can neither
      send traffic to a victim that did not agree to receive it, nor use an
      agreeing peer to cause persistent congestion for other users of the
      network path.

18.  What should this questionnaire have asked?

    - Whether the feature can be used to send traffic to third parties, and
      how much. For a transport API this is the central security question,
      and it is answered in questions 11 and 17.

[HR-TIME]: https://w3c.github.io/hr-time/
[RFC 2914]: https://www.rfc-editor.org/rfc/rfc2914
[RFC 7675]: https://www.rfc-editor.org/rfc/rfc7675
[RFC 8085]: https://www.rfc-editor.org/rfc/rfc8085
[RFC 8445]: https://www.rfc-editor.org/rfc/rfc8445
[RFC 8828]: https://www.rfc-editor.org/rfc/rfc8828
