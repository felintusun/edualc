# Packaging files per format, from package.ncl: the desktop entry, the AppStream metainfo,
# Debian's control files, Fedora's spec, the AUR's PKGBUILDs, the tarball's and the Windows zip's
# file lists, the Windows installer's Inno Setup script, and the Scoop manifest.
# dist/build.nu exports this once, as JSON, and writes the files.
#
# The helpers are statically typed. Their enum types are written out (a named type is a contract
# to the typechecker), so a match that misses a role or format doesn't typecheck.
let schema = import "schema.ncl" in
let p = import "package.ncl" in

let basename : String -> String = fun path => std.array.last (std.string.split "/" path) in
let lines : Array String -> String = fun list => std.string.join "\n" list in
let unique : Array String -> Array String = fun list =>
  std.array.fold_left (fun kept item => if std.array.any (fun other => other == item) kept then kept else kept @ [item]) [] list
in
# A shell word holding `text` as it is.
let quoted : String -> String = fun text => "'%{std.string.replace "'" "'\\''" text}'" in
# `text` broken into lines of at most `width` characters, between words.
let wrapped : Number -> String -> Array String = fun width text =>
  let step = fun state word =>
    if state.line == "" then
      { done = state.done, line = word }
    else if std.string.length state.line + 1 + std.string.length word > width then
      { done = state.done @ [state.line], line = word }
    else
      { done = state.done, line = "%{state.line} %{word}" }
  in
  let last = std.array.fold_left step { done = [], line = "" } (std.string.split " " text) in
  last.done @ [last.line]
in
# The names `list`'s entries have in `distribution`, for those that have one.
let named = fun distribution list =>
  list
  |> std.array.filter (fun entry => std.record.has_field distribution entry)
  |> std.array.map (fun entry => std.record.get distribution entry)
  |> unique
in

# Dates as the changelogs write them, from a release's day.
let weekdays : Array String = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] in
let months : Array String = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"] in
let dated : String -> { weekday : String, day : String, month : String, year : String } = fun date =>
  let parts = std.string.split "-" date in
  # (Named apart from the fields below, which would otherwise refer to themselves.)
  let year_number = std.string.to_number (std.array.at 0 parts) in
  let month_number = std.string.to_number (std.array.at 1 parts) in
  let day_number = std.string.to_number (std.array.at 2 parts) in
  # Sakamoto's method; 0 is Sunday.
  let shifted = if month_number < 3 then year_number - 1 else year_number in
  let div = fun a b => std.number.floor (a / b) in
  let offset = std.array.at (month_number - 1) [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4] in
  let weekday_number = (shifted + div shifted 4 - div shifted 100 + div shifted 400 + offset + day_number) % 7 in
  {
    weekday = std.array.at weekday_number weekdays,
    day = std.array.at 2 parts,
    month = std.array.at (month_number - 1) months,
    year = std.array.at 0 parts,
  }
in
let two_digits = fun number => let text = std.string.from_number number in if number < 10 then "0" ++ text else text in
let rfc2822 = fun date minute => let d = dated date in "%{d.weekday}, %{d.day} %{d.month} %{d.year} 00:%{two_digits minute}:00 +0000" in
let rpm_date = fun date => let d = dated date in "%{d.weekday} %{d.month} %{d.day} %{d.year}" in

let doc_dir = "/usr/share/doc/%{p.name}" in
let page_dir = "/usr/share/%{p.name}" in
let licenses_dir = "/usr/share/licenses/%{p.name}" in
# Where each role's files go in `format`'s package, or that it doesn't ship them.
let folder
  : [| 'Debian, 'Fedora, 'Arch, 'Tarball, 'Windows |] -> [| 'Program, 'UserUnit, 'PageFiles, 'DesktopEntry, 'Icon, 'Metainfo, 'Manual, 'Documentation, 'Notices, 'License |] -> [| 'Into String, 'Left |]
  = fun format role =>
    let usual = fun dir =>
      role
      |> match {
        'Program => 'Into "/usr/bin",
        'UserUnit => 'Into "/usr/lib/systemd/user",
        'PageFiles => 'Into page_dir,
        'DesktopEntry => 'Into "/usr/share/applications",
        'Icon => 'Into "/usr/share/icons/hicolor/scalable/apps",
        'Metainfo => 'Into "/usr/share/metainfo",
        'Manual => 'Into "/usr/share/man/man1",
        'Documentation => 'Into doc_dir,
        'Notices => 'Into dir.notices,
        'License => dir.license,
      }
    in
    format
    |> match {
      # Debian keeps notices with the documentation, and the licence in its copyright file.
      'Debian => usual { notices = doc_dir, license = 'Left },
      'Fedora => usual { notices = licenses_dir, license = 'Into licenses_dir },
      # Arch ships the GPL in its licenses package.
      'Arch => usual { notices = licenses_dir, license = 'Left },
      # One folder, everything in it.
      'Tarball => 'Into "",
      # One folder, with what Windows runs: the programs, the page, and the texts.
      'Windows =>
        role
        |> match {
          'Program => 'Into "",
          'PageFiles => 'Into "",
          'Documentation => 'Into "",
          'Notices => 'Into "",
          'License => 'Into "",
          'UserUnit => 'Left,
          'DesktopEntry => 'Left,
          'Icon => 'Left,
          'Metainfo => 'Left,
          'Manual => 'Left,
        },
    }
in
let mode_of
  : [| 'Program, 'UserUnit, 'PageFiles, 'DesktopEntry, 'Icon, 'Metainfo, 'Manual, 'Documentation, 'Notices, 'License |] -> String
  = fun role =>
    role
    |> match {
      'Program => "0755",
      'UserUnit => "0644",
      'PageFiles => "0644",
      'DesktopEntry => "0644",
      'Icon => "0644",
      'Metainfo => "0644",
      'Manual => "0644",
      'Documentation => "0644",
      'Notices => "0644",
      'License => "0644",
    }
in
# The files `format` ships, each with where it goes, its mode, and whether to gzip it (Debian's
# manual pages; rpmbuild and makepkg compress theirs).
let staged
  : [| 'Debian, 'Fedora, 'Arch, 'Tarball, 'Windows |] -> Array { source : String, role : [| 'Program, 'UserUnit, 'PageFiles, 'DesktopEntry, 'Icon, 'Metainfo, 'Manual, 'Documentation, 'Notices, 'License |] } -> Array { source : String, role : [| 'Program, 'UserUnit, 'PageFiles, 'DesktopEntry, 'Icon, 'Metainfo, 'Manual, 'Documentation, 'Notices, 'License |], path : String, mode : String, gzip : Bool }
  = fun format files =>
    files
    |> std.array.filter_map (fun file =>
      folder format file.role
      |> match {
        'Into dir =>
          let compressed = format == 'Debian && file.role == 'Manual in
          # Built on Windows, the programs are named as Windows runs them.
          let built = if format == 'Windows && file.role == 'Program then file.source ++ ".exe" else file.source in
          let placed = "%{dir}/%{basename built}" in
          'Some {
            source = built,
            role = file.role,
            path = if compressed then placed ++ ".gz" else placed,
            mode = mode_of file.role,
            gzip = compressed,
          },
        'Left => 'None,
      }
    )
in
let shipped = fun format => staged format p.files in
# Lines installing the files `format` ships from under `from` into the tree under `into`.
let install = fun format from into =>
  shipped format
  |> std.array.map (fun file =>
    file.role
    |> match {
      # A folder: the page's files, named by their contents, so not listed one by one.
      'PageFiles => "mkdir -p %{into}%{file.path} && cp -R %{from}%{file.source}/. %{into}%{file.path}/ && find %{into}%{file.path} -type d -exec chmod 0755 {} + && find %{into}%{file.path} -type f -exec chmod %{file.mode} {} +",
      _ => "install -Dm%{file.mode} %{from}%{file.source} %{into}%{file.path}",
    }
  )
  |> lines
in

let newest = std.array.first p.releases in
# Debian's changelog dates each entry after the one before it (lintian's
# latest-changelog-entry-without-new-date), and a release has only its day: the releases of one
# day are a minute apart, oldest first.
let same_day_minutes =
  p.releases
  |> std.array.reverse
  |> std.array.fold_left
    (fun earlier release =>
      earlier
      @ [
        {
          version = release.version,
          minute = std.array.length (std.array.filter (fun other => other.date == release.date) earlier),
          date = release.date,
        }
      ]
    )
    []
in
let same_day_minute = fun release =>
  (std.array.first (std.array.filter (fun entry => entry.version == release.version) same_day_minutes)).minute
in
let licence = std.record.get p.license schema.licences in
let maintainer = "%{p.maintainer.name} <%{p.maintainer.email}>" in
let release_url = fun version => "%{p.homepage}/releases/tag/v%{version}" in
let debian_programs = std.array.filter (fun file => file.role == 'Program) (shipped 'Debian) in
let debian_notices = std.array.first (std.array.filter (fun file => file.role == 'Notices) (shipped 'Debian)) in
# An XML element in the shape Nushell's `to xml` takes.
let element = fun name attrs children => { tag = name, attributes = attrs, content = children } in
let text_element = fun tag text => element tag {} [text] in

{
  name = p.name,
  version = p.version,
  # The newest release's day: the changelogs' date, and the packages' files' times.
  date = newest.date,
  # Where the programs are in the Debian package's tree, for dpkg-shlibdeps.
  programs = std.array.map (fun file => file.path) debian_programs,
  # What the programs may link (dist/build.nu's `check-linked`).
  linked = std.array.map (fun library => library.soname) p.linked,

  desktop =
    m%"
      [Desktop Entry]
      Type=Application
      Name=%{p.title}
      GenericName=%{p.generic_name}
      Comment=%{p.summary}
      Exec=%{p.program} %f
      Icon=%{p.app_id}
      Terminal=false
      Categories=%{std.string.join ";" p.categories};
      Keywords=%{std.string.join ";" p.keywords};
      StartupWMClass=%{p.app_id}
    "%
    ++ "\n",

  # The AppStream component, as Nushell's `to xml` takes it.
  metainfo =
    element
      "component"
      { type = "desktop-application" }
      [
        text_element "id" p.app_id,
        text_element "metadata_license" "CC0-1.0",
        text_element "project_license" p.license,
        text_element "name" p.title,
        text_element "summary" p.summary,
        element "developer" { id = "io.github.felintusun" } [text_element "name" p.maintainer.name],
        element "description" {} [text_element "p" p.description],
        element "launchable" { type = "desktop-id" } ["%{p.app_id}.desktop"],
        element "url" { type = "homepage" } [p.homepage],
        element "url" { type = "bugtracker" } ["%{p.homepage}/issues"],
        element "url" { type = "vcs-browser" } [p.homepage],
        element "content_rating" { type = "oars-1.1" } [],
        element "provides" {} [text_element "binary" p.program],
        element "releases" {} (std.array.map (fun release => element "release" { version = release.version, date = release.date } []) p.releases),
      ],

  debian = {
    # Source-package form for dpkg-gencontrol, which adds the architecture, the installed size
    # and `shlibs:Depends` from dpkg-shlibdeps.
    control =
      let recommends = named "debian" p.recommended in
      m%"
        Source: %{p.name}
        Section: devel
        Priority: optional
        Maintainer: %{maintainer}
        Homepage: %{p.homepage}
        Rules-Requires-Root: no

        Package: %{p.name}
        Architecture: any
        Depends: %{std.string.join ", " (["${shlibs:Depends}"] @ named "debian" p.opened @ named "debian" p.needed)}
        %{if recommends == [] then "" else "Recommends: " ++ std.string.join ", " recommends ++ "\n"}Description: %{p.summary}
         %{lines (wrapped 78 p.description)}
      "%
      ++ "\n",
    changelog =
      p.releases
      |> std.array.map (fun release =>
        m%"
          %{p.name} (%{release.version}-1) unstable; urgency=medium

            * Release %{release.version}: %{release_url release.version}

           -- %{maintainer}  %{rfc2822 release.date (same_day_minute release)}
        "%
      )
      |> std.string.join "\n\n"
      |> (fun text => text ++ "\n"),
    copyright =
      m%"
        Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
        Upstream-Name: %{p.name}
        Source: %{p.homepage}

        Files: *
        Copyright: %{p.copyright}
        License: %{licence.debian}
         On Debian systems, the full text of the license can be found in
         /usr/share/common-licenses/%{licence.common}. The licenses of the crates
         built into the program are in %{debian_notices.path}.
      "%
      ++ "\n",
    files = shipped 'Debian,
  },

  # RPM's macros are written `%{…}` as Nickel's interpolations are, so here Nickel's are `%%{…}`.
  # The manual page's path ends in `*` because rpmbuild compresses it.
  fedora.spec =
    let macro = fun name => "%" ++ "{" ++ name ++ "}" in
    let files = shipped 'Fedora in
    # The package's own folders, which it owns so that removing it removes them.
    let owned = files |> std.array.map (fun file => std.string.replace "/%{basename file.path}" "" file.path) |> std.array.filter (fun dir => std.string.is_match "/%{p.name}$" dir) |> unique in
    m%%"
      # Packages the prebuilt program (see .github/workflows/release.yml).
      %global debug_package %{nil}

      Name:           %%{p.name}
      Version:        %%{p.version}
      Release:        1
      Summary:        %%{p.summary}
      License:        %%{p.license}
      URL:            %%{p.homepage}
      %%{lines (std.array.map (fun library => "Requires:       " ++ library.soname ++ "()(64bit)") p.opened)}
      %%{lines (std.array.map (fun name => "Requires:       " ++ name) (named "fedora" p.needed))}
      %%{lines (std.array.map (fun name => "Recommends:     " ++ name) (named "fedora" p.recommended))}

      %description
      %%{lines (wrapped 78 p.description)}

      %install
      %%{install 'Fedora (macro "_sourcedir" ++ "/") (macro "buildroot")}

      %files
      %%{lines (std.array.map (fun dir => "%dir " ++ dir) owned)}
      %%{lines (std.array.map (fun file =>
          file.role |> match {
            'Documentation => "%doc " ++ file.path,
            'Notices => "%license " ++ file.path,
            'License => "%license " ++ file.path,
            'Manual => file.path ++ "*",
            'Program => file.path,
            'UserUnit => file.path,
            'PageFiles => file.path,
            'DesktopEntry => file.path,
            'Icon => file.path,
            'Metainfo => file.path,
          }) files)}

      %changelog
      %%{std.string.join "\n\n" (std.array.map (fun release => "* " ++ rpm_date release.date ++ " " ++ maintainer ++ " - " ++ release.version ++ "-1\n- Release " ++ release.version ++ ": " ++ release_url release.version) p.releases)}
    "%%
    ++ "\n",

  tarball.files = shipped 'Tarball,

  windows =
    let folder_of = fun version => "%{p.name}-%{version}-x86_64-windows" in
    let zip_url = fun version => "%{p.homepage}/releases/download/v%{version}/%{folder_of version}.zip" in
    let numeric_version = std.array.first (std.string.split "-" p.version) ++ ".0" in
    {
      # The zip's one folder, which it is named after.
      folder = folder_of p.version,
      files = shipped 'Windows,
      icon = "assets/%{p.app_id}.ico",
      # Inno Setup's script for the installer, run beside the zip's folder and icon (dist/build.nu
      # installer-source). It installs for you alone, without an administrator, checks for a
      # running Warte or wartend via AppMutex, replaces the page's hashed files on upgrade, adds
      # Start menu / App Paths / optional user PATH entries, and cleans up what the app registered.
      installer =
        m%"
          ; Written from dist/package.ncl by dist/formats.ncl: change those, not this.

          [Setup]
          AppId=%{p.app_id}
          AppName=%{p.title}
          AppVersion=%{p.version}
          VersionInfoVersion=%{numeric_version}
          VersionInfoDescription=%{p.title} Setup
          VersionInfoCompany=%{p.maintainer.name}
          VersionInfoProductName=%{p.title}
          VersionInfoProductVersion=%{numeric_version}
          AppPublisher=%{p.maintainer.name}
          AppPublisherURL=%{p.homepage}
          AppSupportURL=%{p.homepage}/issues
          AppUpdatesURL=%{p.homepage}/releases
          AppCopyright=Copyright %{p.copyright}
          DefaultDirName={autopf}\%{p.title}
          DisableProgramGroupPage=yes
          PrivilegesRequired=lowest
          ArchitecturesAllowed=x64compatible
          ArchitecturesInstallIn64BitMode=x64compatible
          MinVersion=10.0
          CloseApplications=yes
          CloseApplicationsFilter=*.exe
          RestartApplications=no
          AppMutex=%{p.app_id}.running
          SetupMutex=%{p.app_id}.setup
          ; PrivilegesRequired=lowest has no elevation boundary to guard, and inheriting
          ; RedirectionGuard into postinstall warten.exe breaks user junctions/symlinks for coding
          ; agents, pnpm, Scoop and OneDrive.
          RedirectionGuard=no
          ChangesEnvironment=yes
          SetupIconFile=%{p.app_id}.ico
          UninstallDisplayName=%{p.title}
          UninstallDisplayIcon={app}\%{p.program}.exe,0
          WizardStyle=modern dynamic
          Compression=lzma2/max
          SolidCompression=yes
          LZMANumBlockThreads=1
          TimeStampsInUTC=yes
          TouchDate=%{newest.date}
          TouchTime=00:00
          OutputDir=out
          OutputBaseFilename=%{folder_of p.version}-setup

          [Tasks]
          Name: "addtopath"; Description: "Add %{p.title} to your PATH (lets you run %{p.program} and wartend from a terminal)"; GroupDescription: "Command line:"

          [InstallDelete]
          Type: filesandordirs; Name: "{app}\public"; Check: HasPreviousWarteInstall

          [Files]
          Source: "%{folder_of p.version}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs touch

          [Icons]
          Name: "{autoprograms}\%{p.title}"; Filename: "{app}\%{p.program}.exe"; AppUserModelID: "%{p.app_id}"

          [Registry]
          Root: HKCU; Subkey: "Software\Classes\AppUserModelId\%{p.app_id}"; Flags: dontcreatekey uninsdeletekey
          Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\%{p.program}.exe"; ValueType: string; ValueName: ""; ValueData: "{app}\%{p.program}.exe"; Flags: uninsdeletekey
          Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\%{p.program}.exe"; ValueType: string; ValueName: "Path"; ValueData: "{app}"
          Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\wartend.exe"; ValueType: string; ValueName: ""; ValueData: "{app}\wartend.exe"; Flags: uninsdeletekey
          Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\wartend.exe"; ValueType: string; ValueName: "Path"; ValueData: "{app}"

          [Run]
          Filename: "{app}\%{p.program}.exe"; Description: "{cm:LaunchProgram,%{p.title}}"; Flags: nowait postinstall skipifsilent

          [Code]
          const
            EnvironmentKey = 'Environment';

          function HasPreviousWarteInstall(): Boolean;
          begin
            Result := FileExists(ExpandConstant('{app}\%{p.program}.exe'));
          end;

          function NormalizePathEntry(const S: string): string;
          begin
            Result := Trim(S);
            if Result <> '' then
              Result := RemoveBackslashUnlessRoot(Result);
          end;

          function PathContains(const Paths, Target: string): Boolean;
          var
            Rest, Entry: string;
            Sep: Integer;
          begin
            Result := False;
            Rest := Paths;
            while Rest <> '' do
            begin
              Sep := Pos(';', Rest);
              if Sep > 0 then
              begin
                Entry := Copy(Rest, 1, Sep - 1);
                Delete(Rest, 1, Sep);
              end
              else
              begin
                Entry := Rest;
                Rest := '';
              end;
              if (Entry <> '') and (CompareText(NormalizePathEntry(Entry), Target) = 0) then
              begin
                Result := True;
                Exit;
              end;
            end;
          end;

          procedure EnvAddPath(const Dir: string);
          var
            Paths, Target: string;
          begin
            Target := NormalizePathEntry(Dir);
            if Target = '' then
              Exit;
            if not RegQueryStringValue(HKEY_CURRENT_USER, EnvironmentKey, 'Path', Paths) then
              Paths := '';
            if PathContains(Paths, Target) then
              Exit;
            if (Paths <> '') and (Paths[Length(Paths)] <> ';') then
              Paths := Paths + ';';
            Paths := Paths + Target;
            if not RegWriteExpandStringValue(HKEY_CURRENT_USER, EnvironmentKey, 'Path', Paths) then
              Log(Format('Could not add %s to user PATH', [Target]));
          end;

          procedure EnvRemovePath(const Dir: string);
          var
            Paths, Rest, Entry, Rebuilt, Target: string;
            Sep: Integer;
            Changed: Boolean;
          begin
            Target := NormalizePathEntry(Dir);
            if Target = '' then
              Exit;
            if not RegQueryStringValue(HKEY_CURRENT_USER, EnvironmentKey, 'Path', Paths) then
              Exit;
            Rest := Paths;
            Rebuilt := '';
            Changed := False;
            while Rest <> '' do
            begin
              Sep := Pos(';', Rest);
              if Sep > 0 then
              begin
                Entry := Copy(Rest, 1, Sep - 1);
                Delete(Rest, 1, Sep);
              end
              else
              begin
                Entry := Rest;
                Rest := '';
              end;
              if (Entry <> '') and (CompareText(NormalizePathEntry(Entry), Target) = 0) then
              begin
                Changed := True;
              end
              else if Entry <> '' then
              begin
                if Rebuilt <> '' then
                  Rebuilt := Rebuilt + ';';
                Rebuilt := Rebuilt + Entry;
              end;
            end;
            if Changed then
            begin
              if not RegWriteExpandStringValue(HKEY_CURRENT_USER, EnvironmentKey, 'Path', Rebuilt) then
                Log(Format('Could not remove %s from user PATH', [Target]));
            end;
          end;

          procedure CurStepChanged(CurStep: TSetupStep);
          begin
            if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
              EnvAddPath(ExpandConstant('{app}'));
          end;

          procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
          begin
            if CurUninstallStep = usUninstall then
              EnvRemovePath(ExpandConstant('{app}'));
          end;
        "%
        ++ "\n",
      # The Scoop manifest of the release in Cargo.toml, once its zip's checksum is in
      # releases.json (`just windows-checksum`); null before. Scoop installs for you alone, puts
      # the programs on the PATH and Warte in the Start menu.
      scoop =
        if std.record.has_field "windows_sha256" newest then
          {
            version = p.version,
            description = p.summary,
            homepage = p.homepage,
            license = p.license,
            architecture."64bit" = {
              url = zip_url p.version,
              hash = newest.windows_sha256,
              extract_dir = folder_of p.version,
            },
            bin = std.array.map (fun file => basename file.path) (std.array.filter (fun file => file.role == 'Program) (shipped 'Windows)),
            shortcuts = [["%{p.program}.exe", p.title]],
            checkver = "github",
            autoupdate = {
              architecture."64bit" = {
                url = zip_url "$version",
                extract_dir = folder_of "$version",
              },
              hash.url = "$baseurl/SHA256SUMS",
            },
          }
        else
          null,
    },

  arch =
    let header = fun variant =>
      m%"
        # Maintainer: %{maintainer}
        # Written from dist/package.ncl by dist/formats.ncl: change those, not this.

        pkgname=%{variant.pkgname}%{variant.name_line}
        pkgver=%{p.version}
        pkgrel=1
        pkgdesc=%{quoted (p.summary ++ variant.desc_suffix)}
        arch=(x86_64 aarch64)
        url=%{quoted p.homepage}
        license=(%{quoted p.license})
        # Cargo strips the binary (strip = true), which leaves a debug package nothing to hold.
        # makepkg's LTO would make ring's C objects GCC bitcode, which Rust's linker can't read.
        options=('!debug' '!lto')
        depends=(%{std.string.join " " (unique (named "arch" p.linked @ named "arch" p.opened @ named "arch" p.needed))})
        makedepends=(%{std.string.join " " variant.makedepends})
        optdepends=(
          %{lines (p.recommended
            |> std.array.filter (fun entry => std.record.has_field "arch" entry)
            |> std.array.map (fun entry => quoted "%{entry.arch}: %{entry.why}"))}
        )
      "%
    in
    let body = fun dir =>
      m%"
        prepare() {
          cd "%{dir}"
          export RUSTUP_TOOLCHAIN=stable
          # Every platform's crates: dx bundle reads `cargo metadata` for all of them.
          cargo fetch --locked
        }

        build() {
          cd "%{dir}"
          export RUSTUP_TOOLCHAIN=stable
          export CARGO_TARGET_DIR=target
          cargo build --frozen --release
          # wartend with its page: the server (release, stripped), and the public/ folder it serves
          # (the page's wasm, with the `web` profile wasm-bindgen can read)
          dx bundle --frozen -p warte-server --fullstack @client --platform web --profile web @server --platform server --release
          cp target/dx/wartend/release/web/server target/release/wartend
          # dx gives every Linux build a RUNPATH for libraries bundled beside it, and wartend has none.
          patchelf --remove-rpath target/release/wartend
          rm -rf target/release/public
          cp -R target/dx/wartend/release/web/public target/release/public
        }

        check() {
          cd "%{dir}"
          export RUSTUP_TOOLCHAIN=stable
          cargo test --frozen
          cargo test --frozen -p warte-server --features server
        }

        package() {
          cd "%{dir}"
          %{install 'Arch "" "\"$pkgdir\""}
        }
      "%
    in
    {
      # The PKGBUILD of the release in Cargo.toml, once its tarball's checksum is in
      # releases.json (`just release-checksum`); null before.
      tagged =
        if std.record.has_field "source_sha256" newest then
          header { pkgname = p.name, name_line = "", desc_suffix = "", makedepends = ["cargo", "rust-wasm", "dioxus-cli", "patchelf"] }
          ++ "\n"
          ++ m%"
            source=("$pkgname-$pkgver.tar.gz::$url/archive/refs/tags/v$pkgver.tar.gz")
            sha256sums=('%{newest.source_sha256}')
          "%
          ++ "\n\n"
          ++ body "$pkgname-$pkgver"
          ++ "\n"
        else
          null,
      git =
        header {
          pkgname = "%{p.name}-git",
          name_line = "\n_name=%{p.name}",
          desc_suffix = " (main branch)",
          makedepends = ["cargo", "rust-wasm", "dioxus-cli", "patchelf", "git"],
        }
        ++ "\n"
        ++ m%"
          provides=("$_name")
          conflicts=("$_name")
          source=("git+$url.git")
          sha256sums=('SKIP')

          pkgver() {
            cd "$_name"
            local version
            version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
            printf '%s.r%s.g%s' "$version" "$(git rev-list --count HEAD)" "$(git rev-parse --short=7 HEAD)"
          }
        "%
        ++ "\n\n"
        ++ body "$_name"
        ++ "\n",
      # namcap's messages that are expected, as patterns: it can't see the libraries opened at
      # run time used, and lists the dynamic loader as unused.
      namcap_expected =
        (named "arch" p.opened |> std.array.map (fun name => "Dependency included, but may not be needed \\('%{name}'\\)"))
        @ (
          std.array.map
            (fun file => "Unused shared library '/usr/lib(64)?/ld-linux-[a-z0-9_-]+\\.so\\.[0-9]' by file \\('%{std.string.substring 1 (std.string.length file.path) file.path}'\\)")
            (std.array.filter (fun file => file.role == 'Program) (shipped 'Arch))
        ),
    },
}
