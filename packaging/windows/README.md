# The installer for Windows

- `imapbro.iss`: Inno Setup 7; `dev/release/build-release.ps1` builds it (see
  CLAUDE.md, "Releases").
- `Croatian.isl`: the Croatian messages of Inno Setup, **a changed copy** of
  the unofficial translation in Inno Setup's collection. German and English
  are Inno Setup's own files, unchanged.
- `wizard/`: the wizard's pictures, drawn by `dev/release/wizard.py`.
- `license.txt`: the licence page. A placeholder until the owner writes the
  real one; a release is not built while it is.

## Croatian.isl

- Source: <https://github.com/jrsoftware/issrc/blob/is-7_1_1/Files/Languages/Unofficial/Croatian.isl>
  (tag `is-7_1_1`, last changed in eb79898 on 2026-06-23; translators Milo
  Ivir, Elvis Gambiraža, Krunoslav Kanjuh).
- The file as it was: git blob `ec7f9b49f543ab8a9349c50a31c29190b0843f29`,
  SHA-256 `da7323027cada9d0b7333f1252b60fd31d3584b06bd1a1a89a19d4ae3efde02e`
  (fetched 2026-11-12, the blob checked against GitHub's API). A copy is in
  `dev/release/tools/download/isl/`, which is not checked in.
- Licence: the Inno Setup licence
  (<https://github.com/jrsoftware/issrc/blob/is-7_1_1/license.txt>, here
  `packaging/notices/inno-setup-license.txt`); its point 4 asks that a
  changed version be marked as one, which the head of the file does.
- The changes were made for the publisher's other program on 2026-11-12 and
  are taken over as they are (count · old → new · why, in Croatian, as they
  were recorded):

| Broj | Izmjena |
|---|---|
| 19 | 'ponovo' -> 'ponovno' (standardni oblik) |
| 3 | 'aktualizirati' -> 'ažurirati' (germanizam) |
| 2 | 'Uradi to i u narednim slučajevima' -> 'Učini isto i za sljedeće datoteke' (srbizam) |
| 1 | 'zamijenjivanja datoteke' -> 'zamjene datoteke' (pravopis) |
| 1 | 'Zamijenjivanje nakon' -> 'Zamjena nakon' (pravopis) |
| 1 | 'Veličina datoteke je neispravno' -> 'Veličina datoteke je neispravna' (rod) |
| 1 | 'Kodiranje datoteke je neispravno' -> 'Sažetak (hash) datoteke je neispravan' (krivo značenje (hash nije kodiranje)) |
| 1 | 'izvorišne datoteke' -> 'izvorne datoteke' (ujednačeno s ostalim porukama) |
| 1 | 'Arhiva je pokvarena' -> 'Arhiva je oštećena' (ujednačeno) |
| 1 | 'Neispravan parametar je prenijet u naredbenom retku' -> 'U naredbenom retku je predan neispravan parametar' (oblik glagola) |
| 1 | 'ukoliko je želiš dovršiti' -> 'ako je želiš dovršiti' (stil) |
| 1 | 'Prevodioci:' -> 'Prevoditelji:' (standardni oblik) |
| 1 | '&Pretraži …' -> '&Pregledaj …' (kao u Windowsu (Browse)) |
| 1 | 'na mrežnu jedinicu' -> 'na mrežni pogon' (kao u Windowsu) |
| 2 | 'UNC stazu' -> 'UNC putanju' (putanja, kao u Windowsu) |
| 1 | 'punu stazu' -> 'punu putanju' (putanja) |
| 2 | 'Naziv mape ili staze' -> 'Naziv mape ili putanje' (putanja) |
| 1 | 'upiši ispravnu stazu' -> 'upiši ispravnu putanju' (putanja) |
| 1 | 'PathLabel=&Staza:' -> 'PathLabel=&Putanja:' (putanja) |
| 1 | 'Staza "%1" ne postoji' -> 'Putanja "%1" ne postoji' (putanja) |
| 1 | 'Sustav ukazuje na to, da sljedeću' -> 'Sustav pokazuje da sljedeću' (zarez ispred da) |
| 1 | 'Pritisni "Instaliraj", ako želiš instalirati program. Pritisni "Natrag", ako želiš' -> 'Pritisni "Instaliraj" ako želiš instalirati program. Pritisni "Natrag" ako želiš' (zarez ispred ako) |
| 1 | 'ReadyLabel2b=Pritisni "Instaliraj", ako želiš' -> 'ReadyLabel2b=Pritisni "Instaliraj" ako želiš' (zarez ispred ako) |
| 1 | 'uvjete ugovora, ako želiš' -> 'uvjete ugovora ako želiš' (zarez ispred ako) |
| 1 | 'FinishedHeadingLabel=Završavanje instalacijskog čarobnjaka za [name]' -> 'FinishedHeadingLabel=Instalacija programa [name] je dovršena' (nespretno) |
| 1 | 'FinishedLabelNoIcons=Instalacija je završila instaliranje programa [name].' -> 'FinishedLabelNoIcons=Program [name] je instaliran.' (ponavljanje) |
| 1 | 'FinishedLabel=Instalacija je završila instaliranje programa [name]. Program se može pokrenuti pomoću instaliranih prečaca.' -> 'FinishedLabel=Program [name] je instaliran. Možeš ga pokrenuti pomoću instaliranih prečaca.' (ponavljanje) |
| 43 | '"…"' -> '„…”' (hrvatski navodnici) |
| 1 | 'ReadyLabel1=Instalacija je spremna za instaliranje programa [name].' -> 'Sve je spremno za instaliranje programa [name] na ovo računalo.' (pregled korisnika) |
| 1 | 'FinishedHeadingLabel=Instalacija programa [name] je dovršena' -> '[name] je instaliran' (pregled korisnika; jedan redak) |
| 1 | 'FinishedLabel=Program [name] je instaliran. Možeš ga pokrenuti …' -> 'Instalacija je dovršena. Možeš ga pokrenuti pomoću instaliranih prečaca.' (pregled korisnika) |
| 1 | 'FinishedLabelNoIcons=Program [name] je instaliran.' -> 'Instalacija je dovršena.' (pregled korisnika) |
| 1 | 'ClickNext=Pritisni „Dalje” za nastavak ili „Odustani” za prekid instalacije.' -> 'Pritisni „Dalje” za nastavak.' (dobrodošlica, pregled korisnika) |
| 19 | ' …' -> '…' (bez razmaka ispred trotočke) |
| 1 | 'ReadyMemoDir=Odredišno mjesto:' -> 'Mapa instalacije:' (pregled korisnika 2026-11-12; engleski ostaje Inno-ov) |

The copy addresses the user as "ti", as the translation always did, while
the app itself says "vi". Whether the installer should follow the app is
the owner's to decide.
