# FotoScan

<img src="assets/fotoscan.svg" alt="FotoScan-Icon" width="80">

FotoScan ist eine in Rust entwickelte Anwendung zur Digitalisierung von Papierfotos auf einem SANE-kompatiblen Flachbettscanner unter Linux. Die Benutzeroberfläche verwendet GTK4. Der Canon CanoScan LiDE 400 ist das erste Zielgerät; es wird kein Canon-spezifischer Treiber eingebaut.

**Entwicklungsstand: v0.1.19**

### Experimenteller Dreifachscan zur Staubentfernung

- Der Scanmodus **Einzelscan** bleibt beim Programmstart Standard. Für **Dreifachscan** dieselben Fotos dreimal bei unveränderter Auflösung, auf demselben Scanner und in derselben Scanfläche aufnehmen. Zwischen den Scans jedes Foto um ca. 5–10 mm versetzen (oder drehen). Die Fotos müssen vollständig und ohne Überlappungen erkennbar bleiben.
- Der erste Scan dient als Referenz. Die Folgescans werden nach ihrem Bildinhalt zugeordnet und subpixelgenau affine ausgerichtet; kleine lokale Farbverschiebungen werden als konstante Kanaloffsets ausgeglichen. Nicht ausreichend sicher zugeordnete, ausgerichtete oder verschobene Fotos führen zu einer Meldung und können durch erneuten Scan korrigiert werden. Bis zum Abschluss ist der Export gesperrt; Abbrechen zwischen Scans lässt den ersten Scan verfügbar.
- Nur kompakte, von übereinstimmenden Bildinformationen umgebene Ausreißer (bis ca. 0,8 mm) werden ersetzt, wenn beide Folgescans an derselben Stelle übereinstimmen und vom ersten deutlich abweichen. Die übrigen Originalpixel bleiben unverändert. Kein KI-Verfahren; am Foto fest haftender Staub und bleibende Beschädigungen sind damit nicht entfernbar.
- Die Vorschau lässt sich zwischen Original und korrigiertem Bild umschalten; **Korrekturdetail** zeigt alle korrigierten Stellen vergrößert mit Vorher/Nachher-Vergleich. Zurück/Weiter oder die linke/rechte Pfeiltaste blättern; die Anzeige nennt die aktuelle Stelle und die Gesamtzahl. Beim erneuten Öffnen bleibt die letzte Stelle ausgewählt. Der Export verwendet das korrigierte Bild.
- Zum Einstieg 1200 dpi und Speicherung in 600 dpi wählen. Die drei vollständigen Scans werden während der Berechnung im Speicher gehalten. Die experimentelle Funktion ist auf höchstens 160 Mio. Pixel je Scan und 12 Fotos begrenzt; bei großem Scan kann der Arbeitsspeicherbedarf trotzdem rund 2 GB zusätzlich betragen. Bei knappen Ressourcen Halbe Höhe oder 600 dpi nutzen. Sehr kontrastarme, ähnliche, unvollständig erkannte oder verzerrte Fotos können nicht zuverlässig zugeordnet werden. Die Funktion ist ohne echte Scanner-Testdaten entwickelt und muss an realen Fotos überprüft werden.

## Funktionen

- SANE-Scanner über USB oder Netzwerk suchen und auswählen; fremde Backend-Ausgaben (z. B. HTML) werden bei der Geräteerkennung ignoriert. Die Scanauflösungen werden für den ausgewählten Scanner im Farbmodus von SANE abgefragt; die höchste angebotene Auflösung richtet sich nach dem vom Backend gemeldeten Maximum. Die bevorzugte Auflösung (anfangs 600 dpi) wird beim Gerätewechsel beibehalten, soweit verfügbar, sonst auf eine passende verfügbare Stufe abgesenkt.
- Verlustfreien Farbescan über `scanimage` im Hintergrund erstellen. Während der Übertragung baut sich eine verkleinerte Vorschau Zeile für Zeile auf, soweit das SANE-Backend die Bilddaten bereits liefert. Die vollständige verlustfreie Datei bleibt für die Fotoerkennung und den Export erhalten. Scanbereich **Voll** oder **Halbe Höhe** (volle Breite, obere Hälfte der Scanfläche). Die Anzeige von automatischen SANE-Optionen (`auto|` bzw. `auto||`, beispielsweise beim Canon-pixma-Backend) wird bei der Ermittlung der Auflösungen und Scanfläche berücksichtigt. Die maximale Fläche wird aus den SANE-Geometrieoptionen ermittelt. Auflösungen und Scanfläche werden pro Scanner-ID dauerhaft gespeichert und ohne neue Geräteabfrage wiederverwendet. Bei pixelbasierter Geometrie werden bisher unbekannte Auflösungsstufen einmalig abgefragt und ebenfalls gespeichert. Die Auswahl wird gespeichert; ein unbekannter gespeicherter Wert wird auf Voll zurückgesetzt. Bei fehlender auswertbarer Geometrie ist nur die Standardfläche des Scanners verfügbar.
- Ein vorhandenes Scanbild (JPEG, PNG, TIFF, PNM) öffnen, auch ohne Scanner.
- Mehrere Fotos in einem Scanbild erkennen (auch am Bildrand) und deren geneigte Rechteckgrenzen anzeigen.
- Bereiche manuell durch Aufziehen ergänzen, durch Anklicken auswählen und einzeln löschen.
- Automatische Neigungserkennung mit einer Auflösung von 0,01°: grobe Rechtecksuche in der verkleinerten Scanansicht, anschließend robuste Kantenmessung im Originalscan. Manuelle Korrektur ebenfalls in 0,01°-Schritten; 90°-Drehungen bleiben verlustfrei.
- Automatischer Sicherheitsbeschnitt für alle Fotobereiche bei bekannter Scanauflösung: 0,5 mm pro Kante nach innen. **Zusätzlicher Rand** (0 bis 5 mm in 0,1-mm-Schritten, Standard 0 mm) verringert den Beschnitt: tatsächlicher Beschnitt je Kante = 0,5 mm minus zusätzlicher Rand. Bei 0,5 mm bleibt die erkannte Grenze unverändert; darüber wird vorhandener Scanrand hinzugenommen, begrenzt auf die Scanfläche. Die Vorschau zeigt die tatsächlichen Ausgaberahmen, und der Gesamtbeschnitt wird genau einmal vor der Ausgabe angewendet. Alte Beschnittwerte werden nicht als zusätzliche Randwerte interpretiert; die neue Einstellung beginnt bei 0. Bei importierten Bildern ohne bekannte Scanauflösung wird kein Grundbeschnitt in Millimetern angenommen; stattdessen kann vorhandener Rand um 0 bis 150 Originalpixel hinzugefügt werden.
- JPEG-Ausgabe mit MozJPEG (Voreinstellung: 95 %), alternativ PNG und TIFF. Kompakte Seitenleiste mit Neigung und Drehung in einer Zeile, JPEG-Qualität nur bei JPEG und ständig sichtbarer Schaltfläche zum Speichern.
- Gemeinsames Aufnahmedatum für den Export, z. B. `6.5.2001`, `6.5.01` oder `06.12.2010`, ohne Uhrzeiteingabe. Automatische Formatierung als TT.MM.JJJJ bei Enter oder Verlassen des Felds. Ungültige Kalenderdaten und zukünftige Daten verhindern den Export. Das zuletzt gültige Datum wird gespeichert und bleibt beim nächsten Scan und Programmstart erhalten. Ohne Eingabe wird das heutige lokale Datum verwendet; bei JPEG wird es auch in EXIF geschrieben.
- Sichere, kollisionsfreie Dateinamen mit Datum und Zähler ab `_01`. Pro Datum wird im Zielordner die höchste vorhandene Nummer gesucht und um 1 erhöht, unabhängig von Präfix und Bildformat. Lücken unterhalb der höchsten noch vorhandenen Nummer bleiben frei; Dateien werden nie überschrieben.
- JPEG-Ausgabeauflösung als JFIF-Dichte übernehmen. EXIF: Scannerhersteller (Make), Scannermodell (Model), FotoScan mit Versionsnummer (Software) und tatsächlicher Scanbeginn in lokaler Zeit (DateTimeDigitized). Das Aufnahmedatum (DateTimeOriginal) bleibt unabhängig davon. Bei importierten Scanbildern werden weder Scannerhersteller, Modell, Digitalisierungszeitpunkt noch DPI-Zahl angenommen; FotoScan schreibt seine Softwarekennung.
- Fortschritt, Abbruch, zuletzt verwendete Scanner-, Zielordner- und Ausgabe-Einstellungen.
- Kein KI-Filter, keine Farbrestauration, keine automatische Schärfung. Geneigte Fotos werden in einem einzigen Lanczos3-Interpolationsschritt geraderichtet. Unverdrehte Zuschnitte und 90°-Drehungen benötigen ohne Skalierung keine Interpolation. Scan- und Speicherauflösung (Voreinstellung jeweils 600 dpi) werden getrennt gewählt und gespeichert. Geraderichten und Verkleinern erfolgen gemeinsam mit einem antialiasenden Lanczos3-Filter. Speicherauflösung maximal tatsächliche Scanauflösung, keine Hochskalierung. Bei importierten Bildern bleibt die Originalpixelzahl erhalten.

## Linux (CachyOS / Arch Linux)

Benötigte Laufzeit-Bibliotheken und SANE installieren:

```bash
sudo pacman -S --needed sane gtk4
scanimage -L
```

Der zweite Befehl sollte den angeschlossenen Scanner anzeigen. Falls er fehlt: USB-Verbindung und SANE-Zugriffsberechtigungen prüfen; bei einem CanoScan LiDE 400 das pixma-Backend verwenden.

Unter Ubuntu/Debian: `sudo apt install sane-utils libgtk-4-1`.

Die [GitHub Actions](https://github.com/User14558/FotoScan/actions) erstellen ein ausführbares Linux-x64-Programm. Nach einem erfolgreichen Build die Datei `FotoScan-v0.1.19-Linux-x64.tar.gz` direkt unter **Artifacts** herunterladen. Ein zusätzliches ZIP-Archiv entfällt; das TAR.GZ-Archiv einmal entpacken und starten:

```bash
tar -xzf FotoScan-v0.1.19-Linux-x64.tar.gz
cd FotoScan-v0.1.19-Linux-x64
./FotoScan
```

Kein Wine und keine Rust-Installation zum Starten notwendig. GTK4 und SANE müssen im System installiert sein.

### Bedienung

1. Scanner über USB anschließen, FotoScan öffnen und nach Scannern suchen.
2. Fotos mit Abstand voneinander auf die Glasfläche legen; sie dürfen auch am Glasrand liegen. Den Deckel schließen, möglichst etwas sichtbare Hintergrundfläche lassen. 600 dpi einstellen und **Scannen** anklicken. Wenn vom Scanner unterstützt, eignet sich 1200 dpi bei Bedarf für eine feinere Kantenabtastung; die Ausgabe kann beispielsweise direkt auf 600 oder 300 dpi reduziert werden. Unter **Scanbereich** kann vor dem Scan die gesamte Glasfläche oder nur ihre obere Hälfte gewählt werden. Lege die Fotos an der oberen linken Ecke des Scanbereichs an (entsprechend der Positionsmarkierung des Scanners). Die Begrenzung findet im Scanner statt, nicht erst beim Zuschneiden nach dem Scan. Bei einem Scanner ohne auswertbare Geometrie wird die vom Backend voreingestellte Fläche verwendet.
3. Während des Scans baut sich die Vorschau auf. Nach Abschluss zeigt FotoScan das Scanbild samt erkannten Fotobereichen. Gelb markiert die Auswahl; die Rahmen sind ungefüllt, damit die Fotos unverfälscht sichtbar bleiben. Fehlende Bereiche mit gedrückter linker Maustaste aufziehen; unerwünschte Bereiche auswählen und löschen. Neigung und 90-Grad-Ausgabedrehung lassen sich pro Auswahl ändern. Der Ausgabeausschnitt aller Bereiche liegt automatisch 0,5 mm weiter innen. Mit **Zusätzlicher Rand** kann der Ausgabeausschnitt je Seite relativ zu diesem Grundbeschnitt um 0 bis 5 mm erweitert werden, soweit die vorhandene Scanfläche dies zulässt. Die Umrechnung erfolgt mit der tatsächlichen Scanauflösung, nicht der Speicherauflösung; der Scan im Speicher bleibt unverändert.
4. Zielordner, Dateiformat, Speicherauflösung und ggf. JPEG-Qualität einstellen. Die Speicherauflösung bezieht sich auf den tatsächlich geladenen Scan, nicht auf die Einstellung für den nächsten Scan. Das gemeinsame Aufnahmedatum z. B. als `6.5.2001` oder `6.5.01` eingeben. Das Datum wird beim Bestätigen als `06.05.2001` angezeigt. Jahresangaben mit ein oder zwei Ziffern erhalten das Jahrhundert des jüngsten passenden Jahres bis zum aktuellen Jahr (z. B. `85` = 1985 und `01` = 2001 im Jahr 2026). Ein Tag nach dem heutigen Datum innerhalb dieses Jahres ist ungültig. Mit vier Ziffern kann das Jahrhundert eindeutig angegeben werden. Bleibt das Feld leer, gilt das lokale Datum beim Start des Exports. Bei JPEG wird dieses Datum als DateTimeOriginal gespeichert; `00:00:00` ist der technische Platzhalter für die unbekannte Uhrzeit, damit Programme wie FotoSort das Datum lesen können. Scannerhersteller und -modell stammen aus den getrennten SANE-Geräteangaben. Der Digitalisierungszeitpunkt wird beim Scanbeginn erfasst und bleibt auch bei späterem Export oder Wechsel des ausgewählten Scanners derselbe. Die Dateinamen lauten beispielsweise `Foto_20010506_01.jpg`, `Foto_20010506_02.jpg` usw.
5. **Fotos speichern** erzeugt einzelne Dateien. Anschließend die nächsten Fotos auflegen und erneut scannen. Der vorherige Scan bleibt bis zum erfolgreichen Laden des nächsten Scans im Speicher, aber nicht automatisch auf der Festplatte.

### Dateinummerierung

Die Nummerierung richtet sich nach den vorhandenen JPG-, JPEG-, PNG-, TIF- und TIFF-Dateien des gewählten Zielordners mit demselben Datum und einem numerischen Endzusatz. Sind beispielsweise `Foto_20010506_01.jpg` und `Foto_20010506_03.jpg` vorhanden, erhält das nächste Foto die Nummer `04`. Die Lücke `02` bleibt frei. Die Nummerierung ist pro Datum und Zielordner unabhängig vom Präfix und Ausgabeformat. Ab `99` folgt `100`. Es gibt keine zusätzliche Nummernhistorie: Wird die höchste vorhandene Nummer gelöscht, richtet sich die nächste Nummer nach dem danach verbleibenden Maximum.

## Hinweise zum ersten Entwicklungsstand

Die automatische Erkennung schätzt den Hintergrund aus der gesamten Scanfläche und berücksichtigt schmale, gleichmäßige Scanner-Randstreifen. Fotos dürfen am Rand oder in einer Ecke liegen. Vollständig (bis auf eine kleine Erkennungstoleranz) in einem größeren erkannten Fotorechteck liegende Bildmotive werden bei der automatischen Erkennung verworfen; die Prüfung berücksichtigt die tatsächliche Neigung der Rechtecke. Manuell angelegte Bereiche sind nicht betroffen. Sehr helle oder weiße Fotoränder, überlappende Fotos und nicht unterscheidbare Hintergründe können weiterhin zu ungenauen Ergebnissen führen. Vor dem Speichern die Rahmen kontrollieren. Die Live-Vorschau liest bereits vollständig übertragene Zeilen aus der PNM-Datei und hält nur eine verkleinerte Darstellung im zusätzlichen Speicher. Wenn der Treiber Bilddaten erst am Ende liefert oder kein für die Live-Vorschau unterstütztes Binär-PNM ausgibt, erscheint das Bild wie bisher erst nach Abschluss. Beim Abbrechen bleibt der vorherige Scan erhalten. Die Vorschau zeigt den Scan in verkleinerter Darstellung; die Originalauflösung wird für die Kantenerkennung und als Ausgangspunkt für Zuschnitt und Export verwendet. Der Randbeschnitt wird vor der Lanczos3-Interpolation und Verkleinerung in Originalpixel umgerechnet. Das Aufnahmedatum gilt für den gesamten Export, nicht pro Foto. PNG und TIFF verwenden das Datum im Dateinamen, enthalten in v0.1.19 aber keine zusätzlich geschriebenen EXIF-/DPI-Angaben. Beim Abbrechen eines Exports bleiben bereits vollständig gespeicherte Dateien erhalten.

Die Geräteoptionen können sich je nach Scanner unterscheiden. **Scanner suchen** aktualisiert die Geräteübersicht und verwirft die gespeicherten Eigenschaften der gefundenen Scanner, damit sie bei Auswahl einmalig neu gelesen werden. Beim Programmstart wird nur die Geräteübersicht abgefragt; bereits bekannte Eigenschaften werden aus `scanner-cache.json` im Konfigurationsordner geladen. Beim eigentlichen Scan findet keine zusätzliche Eigenschaftenabfrage statt. Das Auflösungsmaximum bezeichnet die vom SANE-Backend für Farbscans angebotene Auflösung, nicht zwingend die optische Hardware-Auflösung. Sehr hohe Auflösungen benötigen erheblich mehr Arbeitsspeicher, temporären Plattenplatz und Zeit. Wenn sich keine Scanauflösungen abfragen lassen, bleibt Scannen deaktiviert; über Scanner suchen kann die Abfrage wiederholt werden. Die Flächen werden anhand der gemeldeten SANE-Koordinaten und ggf. der Schrittweite berechnet, nicht anhand eines fest hinterlegten A4-Formats. Die vom Sensor definierte obere linke Ecke kann beim Blick auf die Glasfläche gespiegelt erscheinen. Die verbesserte Randerkennung sollte an realen Scanbildern kontrolliert werden.

## Lokaler Build

Rust stable, C-Compiler, NASM, pkg-config und GTK4-Entwicklungsbibliotheken sind erforderlich (CachyOS/Arch beispielsweise `base-devel rust nasm pkgconf gtk4 sane`).

```bash
cargo test --release
# Optional: GUI-Test mit einem virtuellen Display (xvfb-run erforderlich)
xvfb-run -a cargo test --release gui_controls_date_and_resolution -- --ignored
cargo build --release
./target/release/fotoscan
```

Konfiguration: `$XDG_CONFIG_HOME/FotoScan/settings.json` oder `~/.config/FotoScan/settings.json`. Scanbilder werden nicht in dieser Konfiguration abgelegt.
