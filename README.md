# FotoScan

<img src="assets/fotoscan.svg" alt="FotoScan-Icon" width="80">

FotoScan digitalisiert Papierfotos auf einem SANE-kompatiblen Flachbettscanner unter Linux. Die Anwendung wird in Rust mit GTK4 entwickelt; der Canon CanoScan LiDE 400 ist das erste Zielgerät.

**Entwicklungsstand: v0.1.31**

## Bedienung

1. Scanner auswählen, Foto möglichst weit oben auflegen und den Deckel schließen. Im rechten Abschnitt **Scannen** die Scanauflösung (z. B. 600 oder 1200 dpi) und den Scanmodus auswählen.
2. **Scannen** anklicken. Die Vorschau baut sich aus den bereits übertragenen Bildzeilen auf. FotoScan erkennt automatisch genau ein Foto: das mit der obersten Ecke, bei gleicher Höhe das linke.
3. Sobald die vollständige Fotogrenze zuverlässig erkannt wurde und mindestens 10 mm dahinter erfasst sind, wird der laufende Scan automatisch beendet. Nur vollständige, tatsächlich übertragene Bildzeilen werden verwendet. Die Erkennung wird am Originalscan nochmals überprüft. Bei unsicherer Entscheidung wird die vollständige Scannerfläche verwendet bzw. erneut gescannt. SANE-Backends, die ihre Daten erst am Ende liefern, können nicht vorzeitig beendet werden. Der 10-mm-Abstand ist kein Rand im exportierten Bild.
4. Nach dem Scan zeigt die Vorschau ausschließlich das geradegerichtete Foto. Die Neigung wird ausschließlich automatisch ermittelt; **Drehung** ermöglicht 0°, 90°, 180° und 270° im Uhrzeigersinn und beginnt bei jedem neuen Foto mit 0°. Die Vorschau übernimmt Drehung und Rand sofort. Nach dem Scan lässt sich das Foto mit dem Mausrad am Mauszeiger vergrößern oder verkleinern und mit gedrückter linker Maustaste verschieben. Am Rand lässt sich das Foto beim Zoomen ein kleines Stück über die Fotokante hinaus verschieben, damit der dunkle Hintergrund sichtbar wird. Plus/Minus, **100 %** (Originalpixelgröße) und **Einpassen** stehen unter dem Bild zur Verfügung. Beim Wechsel der Scanansicht bleibt der sichtbare Ausschnitt erhalten; die Zoomstufe beeinflusst den Export nicht. Manuelles Zeichnen von Fotobereichen, Öffnen fremder Bilder und manuelle Scanbereichsauswahl sind nicht mehr erforderlich.
5. Zielordner, Dateiformat, Speicherauflösung, JPEG-Qualität, Dateipräfix und Aufnahmedatum wählen. **Foto speichern** legt genau eine Datei an. Für das nächste Foto erneut scannen.

## Bildqualität und Ausgabe

- JPEG mit MozJPEG (Standard 95 %), PNG und TIFF. Scan- und Speicherauflösung sind getrennt einstellbar (Standard 600 dpi). Die Scanauflösung kann nicht kleiner als die Speicherauflösung gewählt werden: Für niedrigere Scanauflösungen zuerst die Speicherauflösung senken. Die Speicherauflösung überschreitet weder die eingestellte noch die tatsächliche Scanauflösung. Geneigte Fotos werden mit einem einzigen antialiasenden Lanczos3-Interpolationsschritt geraderichtet und bei Bedarf verkleinert. Unverdrehte Zuschnitte und 90°-Drehungen benötigen ohne Skalierung keine Interpolation.
- Automatischer Grundbeschnitt 0,5 mm pro Kante. **Zusätzlicher Rand** (0–5 mm in 0,1-mm-Schritten) vermindert diesen Beschnitt; bei 0,5 mm bleibt die erkannte Grenze erhalten, darüber wird vorhandener Scanrand hinzugenommen. Maßgeblich ist die Scanauflösung, nicht die Speicherauflösung. Die Vorschau stellt den resultierenden Zuschnitt dar. Der Originalscan bleibt unverändert.
- Aufnahmedatum z. B. `6.5.2001`, `6.5.01` oder `06.12.2010`; automatische Formatierung als TT.MM.JJJJ bei Enter oder Verlassen des Felds. Ungültige Kalenderdaten und zukünftige Daten verhindern den Export. Das zuletzt gültige Datum wird gespeichert. Ohne Eingabe gilt das heutige lokale Datum. Zweistellige Jahresangaben werden dem jüngsten passenden Jahr bis zum aktuellen Jahr zugeordnet.
- Dateinamen z. B. `Foto_20010506_01.jpg`. Die nächste Nummer richtet sich nach der höchsten vorhandenen Nummer desselben Datums und Zielordners, unabhängig von Präfix und Bildformat. Lücken unterhalb der höchsten noch vorhandenen Nummer werden nicht gefüllt; nach 99 folgt 100. Dateien werden nicht überschrieben. Wird die höchste vorhandene Nummer gelöscht, zählt das verbleibende Maximum.
- JPEG erhält die Ausgabeauflösung als JFIF-Dichte sowie EXIF-Felder für Scannerhersteller (Make), Scannermodell (Model), FotoScan-Version (Software), Digitalisierungszeitpunkt (DateTimeDigitized) und Aufnahmedatum (DateTimeOriginal). Für die unbekannte Aufnahmeuhrzeit wird technisch 12:00:00 geschrieben, damit eine Verschiebung um eine Stunde durch Sommer-/Winterzeit keinen Datumswechsel verursacht. Der Digitalisierungszeitpunkt bleibt unverändert; PNG und TIFF verwenden das Datum im Dateinamen, erhalten derzeit keine zusätzlichen EXIF-/DPI-Angaben.

## Experimenteller Dreifachscan zur Staubentfernung

- Beim ersten Start ist der Einzelscan aktiv; danach wird der zuletzt gewählte Scanmodus wiederhergestellt. Für den Dreifachscan dasselbe Foto dreimal bei unveränderter Auflösung auf demselben Scanner scannen. Zwischen den Scans das Foto um ca. 5–10 mm versetzen oder drehen, sodass Staub auf dem Scannerglas nicht an derselben Stelle des Bildmotivs liegt. Das Foto muss jeweils vollständig sichtbar sein. Weitere Fotos am besten entfernen.
- Die automatisch beendeten Teilscans dürfen unterschiedlich hoch sein. Der erste Scan dient als Referenz. Die Folgescans werden nach ihrem Bildinhalt zugeordnet und subpixelgenau affine ausgerichtet; kleine lokale Farbverschiebungen werden als konstante Kanaloffsets ausgeglichen. Nicht ausreichend sicher zugeordnete, ausgerichtete oder verschobene Fotos können erneut gescannt werden. Bis zum Abschluss ist der Export gesperrt; Abbrechen zwischen Scans lässt den ersten Scan verfügbar.
- Nur kompakte, von übereinstimmenden Bildinformationen umgebene Ausreißer (bis ca. 0,8 mm) werden korrigiert, wenn beide Folgescans übereinstimmen. Lokale subpixelgenaue Ausrichtung und Farbkorrektur der Umgebung, Schutz echter Motivkanten, sanfte Übergänge in einem schmalen Saum und eine abschließende Prüfung der Farbgradienten reduzieren Fehlkorrekturen. Im Zweifel bleibt das Original unverändert. Fest haftender Staub und bleibende Beschädigungen sind damit nicht entfernbar.
- Nach Abschluss stehen die direkt anwählbaren Schaltflächen **Scan 1**, **Scan 2**, **Scan 3** und **Verbessertes Bild** unter der Vorschau bereit. Die Vorschauen verwenden die Koordinaten des ersten Scans, Drehung, zusätzlicher Rand und Bildausschnitt gelten gemeinsam. Beim Zoomen werden bei Bedarf hochaufgelöste Ausschnitte nachgeladen. Die Originaldaten der beiden Folgescans werden temporär und verlustfrei im Benutzer-Cache zwischengespeichert und beim nächsten Foto bzw. Beenden freigegeben; falls nicht genügend Speicherplatz verfügbar ist, bleiben diese beiden Vorschauen in Vorschauauflösung sichtbar. **Korrekturdetail** zeigt jede Korrektur vergrößert im Vorher/Nachher-Vergleich. Zurück/Weiter oder die Pfeiltasten blättern; die letzte Position bleibt beim erneuten Öffnen erhalten. Jede Korrektur kann einzeln deaktiviert bzw. wieder aktiviert werden. Exportiert wird stets das verbesserte Bild mit den noch aktiven Korrekturen, auch wenn gerade ein Originalscan angezeigt wird.
- Zum Einstieg 1200 dpi und Speicherung in 600 dpi wählen. Die drei Scans werden während der Berechnung im Speicher gehalten. Die Funktion ist auf höchstens 160 Mio. Pixel je Scan begrenzt; der zusätzliche Arbeitsspeicherbedarf kann rund 2 GB betragen. Bei knappen Ressourcen das Foto weiter oben auflegen oder 600 dpi verwenden. Die Funktion muss an realen Fotos überprüft werden.

## Scanner

FotoScan findet SANE-Scanner über USB und im Netzwerk. Fremde Backend-Ausgaben (z. B. HTML) werden bei der Geräteerkennung ignoriert. Verfügbare Farbscan-Auflösungen und maximale Fläche werden pro Scanner-ID dauerhaft in `scanner-cache.json` gespeichert. Das Auflösungsmaximum bezeichnet die vom SANE-Backend angebotene Auflösung, nicht zwingend die optische Hardware-Auflösung. Pixelbasierte Geometrien werden bei bisher unbekannter Auflösung einmalig abgefragt. **Scanner suchen** aktualisiert Geräte und gespeicherte Eigenschaften. Falls die Geometrie nicht auswertbar ist, verwendet FotoScan die vom Backend voreingestellte Fläche.

Fotos am Scanrand werden berücksichtigt. Bei sehr hellen Fotorändern, überlappenden Fotos oder schlecht unterscheidbarem Hintergrund kann die Erkennung ungenau sein. Vor dem Speichern die Vorschau prüfen. Falls kein Foto erkannt wird, neu auflegen und scannen. Wenn das Backend keine fortlaufenden Bilddaten bereitstellt, erscheint die Vorschau erst nach Abschluss. Beim manuellen Abbrechen bleibt der vorherige Scan erhalten. Hohe Auflösungen benötigen erheblichen Speicher, temporären Plattenplatz und Zeit.

## Linux (CachyOS / Arch Linux)

```bash
sudo pacman -S --needed sane gtk4
scanimage -L
```

Der zweite Befehl sollte den angeschlossenen Scanner anzeigen. Falls er fehlt: USB-Verbindung und SANE-Zugriffsberechtigungen prüfen; bei einem CanoScan LiDE 400 das pixma-Backend verwenden.

Unter Ubuntu/Debian: `sudo apt install sane-utils libgtk-4-1`.

Die [GitHub Actions](https://github.com/User14558/FotoScan/actions) erstellen ein ausführbares Linux-x64-Programm. Nach einem erfolgreichen Build die Datei `FotoScan-v0.1.31-Linux-x64.tar.gz` direkt unter **Artifacts** herunterladen, einmal entpacken und starten:

```bash
tar -xzf FotoScan-v0.1.31-Linux-x64.tar.gz
cd FotoScan-v0.1.31-Linux-x64
./FotoScan
```

Kein Wine und keine Rust-Installation zum Starten notwendig. GTK4 und SANE müssen im System installiert sein.

Das FotoScan-Symbol ist in die Programmdatei eingebettet. Für das Anwendungsmenü und die Taskleiste unter KDE Plasma (insbesondere Wayland) kann der entpackte Ordner zusätzlich ohne Administratorrechte registriert werden:

```bash
./install-desktop.sh
```

Der Menüeintrag und das Icon werden im benutzerspezifischen XDG-Datenverzeichnis abgelegt. Das Programm bleibt im entpackten Ordner. Nach Verschieben oder Wechsel auf eine neue Version das Skript erneut ausführen.

## Lokaler Build (für Entwickler)

Rust stable, C-Compiler, NASM, pkg-config, `glib-compile-resources` und GTK4-Entwicklungsbibliotheken sind erforderlich (CachyOS/Arch beispielsweise `base-devel rust nasm pkgconf gtk4 sane`).

```bash
cargo test --release
xvfb-run -a cargo test --release gui_controls_date_and_resolution -- --ignored
cargo build --release
./target/release/fotoscan
```

Konfiguration: `$XDG_CONFIG_HOME/FotoScan/settings.json` oder `~/.config/FotoScan/settings.json`. Gespeichert werden Scannerwahl, Scan- und Speicherauflösung, Scanmodus, zusätzlicher Rand in Millimetern, Zielordner, Dateiformat, JPEG-Qualität, Dateipräfix und Aufnahmedatum. Frühere Einstellungen für Scanbereich und Pixelrand werden ignoriert. Drehung, Zoom, Bildposition und Korrekturauswahl betreffen nur das jeweilige Foto und werden nicht dauerhaft gespeichert. Die Scanner-Eigenschaften liegen getrennt in `scanner-cache.json`. Scanbilder werden nicht in dieser Konfiguration abgelegt.
