# Automatic Edge routing

Zerun connects to the same production Edge backend through
`https://edge.550w.host` and `https://edge.puqing.work`. The second address
reaches the Worker through a relay. Desktop, iOS and Android use the same
router for authentication, synchronization, device relay and preview signaling.
Custom and development Edge URLs use their configured address directly.

At startup and after a network change, the first valid `/health` response wins.
Probes run concurrently with a three-second timeout and carry no credentials.
The last working address is saved locally as a hint for when both probes fail.
Later checks can choose a consistently faster entrance for new requests.
Healthy WebSocket connections keep their current entrance.

Failed WebSocket upgrades can try the other entrance. HTTP GET and HEAD requests
can retry once on the other entrance after a transport failure or HTTP 408, 502,
503 or 504. The router sends mutations, including sign-in code exchanges and
token refreshes, once. Synchronization reconnects carry their existing cursors
and use the protocol's own delivery and retry rules.
