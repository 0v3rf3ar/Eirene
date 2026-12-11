# Remote browser interface

[Documentation](../README.md) / Guides / Remote browser interface

On Linux or macOS, run `/rc` in the session you want to share. Copy the pairing link to a browser on the same network. Name your device and request access. Match the pairing code shown in the browser with the code shown in Eirene, then approve the device in the terminal.

Use `/remote-control-setup` to choose localhost, all interfaces, a custom domain, or a proxy domain and set a fixed or random port and path for the next listener. For HTTPS on all interfaces, install and trust the CA certificate at the path printed by Eirene before opening the link. See [Remote control in the terminal guide](terminal-interface.md#remote-control) for listener and proxy setup.

The browser shows the active session using the terminal theme. It can send messages and file attachments, answer questions, handle approvals, and preview artifacts from the session. Type `/` to see the available browser commands. The browser and host terminal scroll independently, while approved browsers share the remote viewport.

To add Eirene to an iPhone Home Screen, open its pairing URL in Safari and use **Add to Home Screen**. A fixed port and path let you reuse the URL when the host address stays the same. Approve each device again when you start a new listener.

Run `/rc stop` from the host terminal to close the listener and disconnect its clients.
