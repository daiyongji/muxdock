# Updater public key

`public-key.txt` is the public half of the key that signs MuxDock's update
packages (the `.sig` file beside each `.msi` and `.app.tar.gz`). Release
builds embed it, and an installed MuxDock refuses an update whose signature
does not verify against it.

The release workflow (`.github/workflows/release.yml`) reads the key from
here. The private key never enters this repository or its CI: the maintainer
signs the update packages on their own machine after downloading the build.
