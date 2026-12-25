# FotoScan

<img src="assets/fotoscan.svg" alt="FotoScan-Icon" width="80">

FotoScan ist eine in Rust entwickelte Anwendung zur Digitalisierung von Papierfotos auf einem SANE-kompatiblen Flachbettscanner unter Linux. Die Benutzeroberfläche verwendet GTK4. Der Canon CanoScan LiDE 400 ist das erste Zielgerät; es wird kein Canon-spezifischer Treiber eingebaut.

**Entwicklungsstand: v0.1.0**

## Funktionen

- SANE-Scanner suchen und auswählen; Scanauflösung 150, 300, 600 oder 1200 dpi (Voreinstellung: 600 dpi).
- Verlustfreien Farbescan über `scanimage` im Hintergrund erstellen.
- Ein vorhandenes Scanbild (JPEG, PNG, TIFF, PNM) öffnen, auch ohne Scanner.
- Mehrere Fotos in einem Scanbild erkennen und deren geneigte Rechteckgrenzen anzeigen.
- Bereiche manuell durch Aufziehen ergänzen, durch Anklicken auswählen und einzeln löschen.
- Ausgewählten Fotobereich neigen oder für den Export um 90 Grad drehen.
- JPEG-Ausgabe mit MozJPEG (Voreinstellung: 95 %), alternativ PNG und TIFF.
- Optionales gemeinsames EXIF-Aufnahmedatum für die JPEGs eines Exportvorgangs; keine erfundenen Aufnahmedaten.
- Sichere, kollisionsfreie Dateinamen mit _01, _02 usw.; bereits vorhandene Dateien werden nie überschrieben.
- JPEG-Scanauflösung als JFIF-Dichte übernehmen. Bei importierten Scanbildern wird keine DPI-Zahl angenommen.
- Fortschritt, Abbruch, zuletzt verwendete Scanner-, Zielordner- und Ausgabe-Einstellungen.
- Kein KI-Filter, keine Farbrestauration, keine automatische Schärfung. Bei gedrehten Fotos ist eine einmalige bilineare Interpolation für das Geraderichten erforderlich.

## Linux (CachyOS / Arch Linux)

Benötigte Laufzeit-Bibliotheken und SANE installieren:

```bash
sudo pacman -S --needed sane gtk4
scanimage -L
```

Der zweite Befehl sollte den angeschlossenen Scanner anzeigen. Falls er fehlt: USB-Verbindung und SANE-Zugriffsberechtigungen prüfen; bei einem CanoScan LiDE 400 das pixma-Backend verwenden.

Unter Ubuntu/Debian: `sudo apt install sane-utils libgtk-4-1`.

Die [GitHub Actions](https://github.com/User14558/FotoScan/actions) erstellen ein ausführbares Linux-x64-Programm. Nach einem erfolgreichen Build die Datei `FotoScan-v0.1.0-Linux-x64.tar.gz` direkt unter **Artifacts** herunterladen. Ein zusätzliches ZIP-Archiv entfällt; das TAR.GZ-Archiv einmal entpacken und starten:

```bash
tar -xzf FotoScan-v0.1.0-Linux-x64.tar.gz
cd FotoScan-v0.1.0-Linux-x64
./FotoScan
```

Kein Wine und keine Rust-Installation zum Starten notwendig. GTK4 und SANE müssen im System installiert sein.

### Bedienung

1. Scanner über USB anschließen, FotoScan öffnen und nach Scannern suchen.
2. Fotos mit Abstand voneinander auf die Glasfläche legen. Den Deckel schließen, möglichst ausreichend freie Hintergrundfläche lassen. 600 dpi einstellen und **Scannen** anklicken. Ein Scan verwendet die vom Backend voreingestellte Fläche.
3. FotoScan zeigt danach das Scanbild samt erkannten Fotobereichen. Gelb markiert die Auswahl. Fehlende Bereiche mit gedrückter linker Maustaste aufziehen; unerwünschte Bereiche auswählen und löschen. Neigung und 90-Grad-Ausgabedrehung lassen sich pro Auswahl ändern.
4. Zielordner, Dateiformat und Qualität einstellen. Bei JPEG optional das gemeinsame ursprüngliche Aufnahmedatum im Format JJJJ-MM-TT HH:MM:SS eingeben. Es kann leer bleiben.
5. **Fotos speichern** erzeugt einzelne Dateien. Anschließend die nächsten Fotos auflegen und erneut scannen. Der vorherige Scan bleibt bis zum erfolgreichen Laden des nächsten Scans im Speicher, aber nicht automatisch auf der Festplatte.

## Hinweise zum ersten Entwicklungsstand

Die automatische Erkennung verwendet eine lokale Bildanalyse mit Hintergrundfarbschätzung und zusammenhängenden Bildbereichen. Weiße Fotoränder, sehr helle Bilder, überlappende Fotos oder Fotos am Glasrand können zu ungenauen Ergebnissen führen. Vor dem Speichern die Rahmen kontrollieren. Die Vorschau zeigt den Scan in verkleinerter Darstellung; die Originalauflösung wird für Zuschnitt und Export verwendet. Das Aufnahmedatum kann derzeit nur für den gesamten JPEG-Export gesetzt werden, nicht pro Foto. PNG und TIFF enthalten in v0.1.0 keine zusätzlich geschriebenen EXIF-/DPI-Angaben. Beim Abbrechen eines Exports bleiben bereits vollständig gespeicherte Dateien erhalten.

Die Geräteoptionen können sich je nach Scanner unterscheiden. Der Praxistest am LiDE 400 und die weitere Verbesserung der Erkennung sind die nächsten Entwicklungsschritte.

## Lokaler Build

Rust stable, C-Compiler, NASM, pkg-config und GTK4-Entwicklungsbibliotheken sind erforderlich (CachyOS/Arch beispielsweise `base-devel rust nasm pkgconf gtk4 sane`).

```bash
cargo test --release
cargo build --release
./target/release/fotoscan
```

Konfiguration: `$XDG_CONFIG_HOME/FotoScan/settings.json` oder `~/.config/FotoScan/settings.json`. Scanbilder werden nicht in dieser Konfiguration abgelegt.
