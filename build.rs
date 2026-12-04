// Pause — Windows session snapshot
// build.rs: embeds the app manifest so Windows knows this is a standard
// user app with NO internetClient / internetClientServer capabilities.

fn main() {
    println!("cargo:rerun-if-changed=assets/pause.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/pause.ico");
        res.set_manifest(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <assemblyIdentity
    version="0.1.0.0"
    processorArchitecture="*"
    name="Pause.SessionSnapshot"
    type="win32"/>
  <description>Pause — Windows session snapshot</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <!-- Standard user — no elevation required -->
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 / 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <!-- NOTE: No internetClient or internetClientServer capability is declared.
       Pause is 100% offline. All network calls go to 127.0.0.1 (your own
       browser's DevTools port) and never leave this machine. -->
</assembly>"#);
        res.compile().unwrap_or_else(|e| {
            // Non-fatal: manifest embedding failing won't break functionality
            eprintln!("cargo:warning=winres manifest embed failed: {e}");
        });
    }
}
