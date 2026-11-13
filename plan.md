# Synk - a peer to peer file sharing service.

I want to create a peer-to-peer file sharing service. The UI designs are in designs directory. The deliverables should be:

- server
- clients (android, ios, mac-os arm64) - future: windows, linux

How it works:

1. I register my device with a username (unique) and I authenticate using the device's native authentication e.g. fingerprint, password etc.
2. In the designs, there is an option to add a device to an account, scrap this and let it be one account per device. You can save other devices as yours though.
3. File sharing looks like a chat box, take the UI/UX from the designs.
4. I want to prioritise:
    - peer to peer connections over the internet. If one device is offline, the file stays on the server for 24 hours and then gets deleted.
    - speed: upload and download. Use all tricks to maintain quality and have good speed even on bad networks.
    - Allow compression and file spliting during transfers if it will help with speeds.
    - if network is lost mid-transfer, I want it to be resumable.


