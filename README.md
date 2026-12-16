<p align="center">
  <img src="assets/banner.png" width="1600" alt="Spotlight Vault. Windows Spotlight photos, kept in your own folder.">
</p>

<p align="center">
  Download Windows Spotlight photos in 4K and set any of them as your wallpaper.<br>
  Windows Spotlight itself can stay turned off.
</p>

<p align="center">
  <a href="https://github.com/zxkodas/spotlight-vault/releases/latest/download/Spotlight-Vault.exe"><b>Download Spotlight-Vault.exe</b></a>
</p>

<img src="assets/grid.png" width="1800" alt="The photo grid, with search at the top and the fetch button at the bottom">

## Using it

Put the `.exe` in its own folder and open it. Choose **Start first fill** and photos start to arrive, about 2 MB each. Pause whenever you like and carry on later. In December 2026 a full first fill came to 431 photos, just under 1 GB.

Open a photo to read its story, mark it as a favorite, or set it as your wallpaper. Turn on **Daily top-up** to look for new photos once a day.

<img src="assets/photo.png" width="1800" alt="An open photo next to its place name, story and the Set as wallpaper button">

Photos, previews and favorites all stay next to the `.exe`. There is no account and no installer.

It runs on 64-bit Windows and was tested on Windows 11. The `.exe` is not signed, so Windows may warn you the first time you open it.

## Building it

With [Rust](https://rustup.rs) and the Visual Studio C++ build tools installed:

```
cargo build --release
```

## About the photos

They belong to their photographers and agencies, and the app saves each credit with the photo. Keep them for personal use. This repository contains none of them: the scenes in the screenshots were drawn as stand-ins.

Thanks to [Spotlight-Downloader](https://github.com/ORelio/Spotlight-Downloader) for documenting the Spotlight API. This project is not affiliated with Microsoft.

## License

The code is under the [MIT license](LICENSE). The photos it downloads are not.
