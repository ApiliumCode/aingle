# Your first graph in AIngle Studio

[Español](es/getting-started.md) · [AIngle](../../README.md)

**What does Station 1 measure?** Find the answer in the seven RDF statements bundled with Studio and verify it against a second station. This exercise reads the sample without changing its history. You need Docker running in Linux container mode and a browser on the same computer. No Rust build, account, model or external dataset is required.

## 1. Start Studio

Run this single line in a terminal. The first run downloads Studio and Córtex together for Linux AMD64 or ARM64.

```sh
docker run -d --name aingle-studio --init --read-only --cap-drop ALL --security-opt no-new-privileges --tmpfs /tmp:mode=1777,size=64m -p 127.0.0.1:48188:48188 -v aingle-studio-data:/data apilium/aingle-studio:0.13.0
```

Check readiness with `docker ps --filter name=aingle-studio`. Once the container is healthy, open [Studio on this computer](http://127.0.0.1:48188/). Keep the port on loopback. Local processes on the same machine can read the sample.

## 2. Follow a relationship

1. Find **AIngle Lab** in **Explorer**. Two arrows labelled `contains` point to **Station 1** and **Station 2**.
2. Select **Station 1**, then choose **Center and explore** in the inspector. On a small screen, scroll the inspector if necessary.
3. Find the arrow labelled `reads`. Its target is **Temperature**. Switch to **Table** to see the same relationship as a row.

The subject is Station 1, the predicate is `reads` and the object is the text `Temperature`. The graph describes what the station measures. It contains no live temperature reading.

## 3. Check your result

Reload [the explorer](http://127.0.0.1:48188/) and repeat with **Station 2**. The result should be **Pressure**.

| Subject | Predicate | Object |
| --- | --- | --- |
| `urn:studio:station1` | `urn:studio:reads` | `"Temperature"` |
| `urn:studio:station2` | `urn:studio:reads` | `"Pressure"` |

The sample is a registered read-only index. To record your own changes, use **My graph** with an enrolled identity. [Signed revisions and optional witnesses](../../crates/aingle_cortex/WITNESSES.md) explains what the node signs and how independent peers can attest to history.

## Stop and return

Run `docker stop aingle-studio` to stop it. Run `docker start aingle-studio` to return. The named volume `aingle-studio-data` persists independently of the container. Keep it private and back it up before upgrading.

- **Name already in use** — inspect `docker ps -a --filter name=aingle-studio`. Start an existing stopped container instead of creating a second one.
- **Port 48188 is busy** — check `docker ps` for another Studio instance, including Compose. Open that instance if it is yours. Standalone and Compose installations use separate volumes by default.
- **Page unavailable** — use the exact loopback URL above and check `docker logs --tail 50 aingle-studio`. Wait for startup before retrying.

For a separate native build, follow the [engine instructions](../../README.md#getting-started).
