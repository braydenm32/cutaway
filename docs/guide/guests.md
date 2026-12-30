[← The manual](README.md)

# Remote guests

## Remote guests

1. **Sources › Other ▾ › Guests:** tick **let guests join by link** and press
   **＋ Guest spot** for each guest. A spot is a video source and an audio
   input of the same name, so it can go in scenes, be recorded and be mixed
   like any camera and mic. Press **Apply** on the bar at the bottom.
2. **Send the link:** the guests panel (and the settings) show each spot's
   link: press **Copy link** and send it by message or email. The first time,
   Cutaway downloads Cloudflare's small tunnel program (or uses `cloudflared`
   if it's installed); the address is new each time Cutaway starts, so send
   links on the day. For links you can send days ahead, use Tailscale Funnel
   (below).
3. **The guest** opens the link in Chrome, Edge, Safari or Firefox, checks
   their camera and mic, types their name and presses **Join**. Above the
   button the page tells them that the show gets their picture, voice and
   name and may be recorded, streamed or published, so they know before
   they join (in many places you need their agreement to record them). Their spot
   turns green with their name, and a message in Cutaway says so ("Maya
   joined as Guest 1"). They hear the show without their own voice.

   Two things are off until you turn them on:
   - **Hearing your talkback:** in **Sound › Other ▾ › Headphones & talkback**,
     under **Talkback**, choose **Your mic** and tick **remote guests too**
     (beside **Guests hear it**). Choose a mic you use only for talkback: it's
     left out of the recording and the stream all the time, and guests hear it
     only while you hold **TALK**. If you're on the show yourself, guests already hear your show mic,
     so you don't need this to talk to them.
   - **Seeing the program:** in **Sources › Other ▾ › Guests**, tick
     **the program** (beside **Guests see**).

   Set these before you send the link. A guest who already has the page open
   gets the change when they reload it and press **Join** again (if they're
   on, they drop out of the show for a moment).
4. **During the show:** take their spot like any camera; their level is on
   their audio strip; hold **✕** for a second to disconnect them (a quick
   click only says so, so a slip beside **Copy link** can't drop their call).
   Their page then says the show has ended their call, and they come back
   only if they press **Join again**.

- **When a guest leaves:** they press **Leave** on their page. Their spot goes
  back to waiting in the guests panel, and the Log notes it, with no message on
  the Show screen. If they were on air, it counts as a source that dropped: a
  message and an orange red label on the program say so.
- **If a guest's connection drops,** a message says so ("Getting Maya back:
  their connection dropped"), as a warning on the status light too if they're
  on air. Their page says **Reconnecting…** and
  gets back by itself, with the same name, camera and mic, in the same spot,
  so your scenes and keys still point at them. The guests panel says
  "reconnecting…" beside their name, and their spot shows it too until
  they're back, and then a message says that too. After two minutes without them the spot goes back to waiting,
  but their page keeps trying for ten minutes. Then it turns their camera and
  microphone off and asks them to press **Join again**, so a laptop shut after
  one show never joins the next by itself. A screen they were sharing comes
  back too. If they reload the page instead, they press **Join** again.
- **One device at a time:** each link is for one guest on one device. If they
  join on another (their phone instead of the laptop, say), the newer one
  takes over, and the first page says so and stops, with a button to use it
  instead. Anyone who has a guest's link can join in that guest's spot, and
  **✕** only takes off whoever is on it now: to shut a link for good, remove
  the spot and add a new one, which has a new link.
- **Changing camera or mic:** guests press **Camera & mic** on their page to
  pick another camera, microphone or speaker without leaving the show. If a
  headset is unplugged, their page tells them and carries on with the
  computer's usual microphone (or says that you can't hear them, if there
  isn't one).
- **No working camera:** the page says why (none found, not allowed, or busy
  in another app such as Zoom), with a **Try again** button, or they can
  press **Join with voice only**. Their spot then shows their name in place of
  a picture, in scenes and in their own recorded file. If they find a camera
  later, they pick it under **Camera & mic**. Someone who presses **Camera
  off** while they're on shows as their name in the same way, until they turn
  it back on.
- **Nothing before Join:** opening the page, or pressing **Join again**, only
  shows guests their own camera. Nothing of them is recorded or sent to the
  show until they press **Join**. The same goes if they open another page and
  come back with the browser's Back button.

- **Their ON AIR light:** a guest's page says **ON THE SHOW** in green while
  they're connected, and a big red **ON AIR**, with a red frame round their
  picture, while they're in the program: their camera, a close-up of it, or
  the screen they're sharing. It turns red as soon as you take a scene with
  them in it, and green again once they've gone from the picture or the
  program has faded to black. It follows what's in the program whether or not
  you're recording or live. If the page loses touch with Cutaway it says so,
  and to act as if they're on air until it's back. A phone camera's page gets
  the same red light, for whoever is holding it.

- **Written notes:** press **✉** beside a guest in the guests panel, type a
  line and press **Enter** (**Esc** closes the box), or click a ready-made
  one: "On in 2 minutes", "You're muted" or "Wrap up". It pops up large on
  that guest's page for 12 seconds, without a sound (their mic would pick it
  up), then stays as a small line with its time until the next one. With
  more than one guest on, tick **All guests** to send it to everyone. A note
  can be up to 200 characters, and only the guests you send it to get it.
  Guests can't write back. A guest who's sharing their whole screen shares
  the note too if their guest page is showing on it, so ask them to share one
  window instead.

- **Screen share:** tick **Screen share** beside a guest's spot and apply.
  That adds a source called "*Name*'s screen", and their page gets a
  **Share screen** button. They pick the whole screen, one window or a
  browser tab, and it arrives on that source (sharp for slides and text, up
  to 1080p), separate from their camera, so a scene can show both side by
  side. **Stop sharing** on their page, or **✕** on the screen's row in the
  guests panel, ends it. Sharing needs a computer (Chrome, Edge or Safari);
  phones and tablets don't offer it.

- **Connection warnings:** every couple of seconds each guest's browser (and
  each phone camera) tells Cutaway how its connection is holding up: how much
  of the picture is getting lost, how far behind it is, its frame rate and
  whether the upload is holding it back. Signal bars beside the guest in the
  guests panel show it (hover for the reason), and a **Weak connection** or
  **Poor connection** tag appears on their tile, so you can take them off
  air or ask them to move before their picture freezes. A guest whose
  picture stops coming shows as poor straight away. Bad news shows at once
  and good news once it has lasted a few seconds, so it doesn't flicker.
  The guest sees a line on their own page too, with what might help.

- **Firewalls:** guests connect directly to Cutaway (WebRTC), which works on
  almost every home and mobile network. A few office, school and hotel
  networks block that; set a TURN server (Cloudflare Calls, Twilio, your own
  coturn) under **Strict networks (TURN)**, in the **TURN server** box, to relay for them.
  Guests' browsers are given the relay's username and password, so use a
  login just for this. With a server set up with a shared secret (coturn's
  `use-auth-secret`), put the secret in **Password** and tick **Made from a
  shared secret**: each guest then gets a login of their own that stops
  working after a day, and the secret never leaves your computer.
- **Links that stay the same (Tailscale Funnel):** install
  [Tailscale](https://tailscale.com/download) and sign in (a free account),
  then choose **Tailscale Funnel** under **Reached through** and apply.
  The first time, Cutaway shows a link to allow Funnel for your Tailscale
  network; after that it connects by itself whenever Cutaway starts. Links
  look like `https://your-mac.tail1234.ts.net/g/…` and keep working from one
  show to the next, so you can send them days ahead. The address is named
  after the computer: renaming it in Tailscale changes the links.
- **Your own address:** instead of the tunnel, choose **my own https://
  address** and forward it to the guest port (8792); browsers only allow the
  camera on https pages (on an `http://` link, the guest's page says so).
- **Echo:** ask guests to wear headphones; their browser's echo cancellation
  handles the rest.
- **Backup recordings:** tick **Backup recordings** and, while you record,
  each guest's browser also records them and sends it in pieces into the
  recording's `Guests` folder (`Guest_1_backup.webm` or `.mp4`, with a note of
  when it starts). If their connection is slow, it finishes after you stop;
  their page asks them to keep it open until it's done, and the guests panel
  shows how much has arrived. Their page tells them it's happening. If the main
  recording drive stops, their recording ends there and carries on in a new
  file on the backup drive; what hadn't arrived by then is missing from it. If
  some of it couldn't be saved, their page says so when it's done.
