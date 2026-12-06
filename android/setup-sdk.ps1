# One-time: accept the Android SDK licenses (you answer "y" yourself) and install
# the SDK packages the app builds against into D:\Android\sdk.
$ErrorActionPreference = 'Stop'
$root = 'D:\Android'
$env:JAVA_HOME = Get-ChildItem "$root\jdk-17*" -Directory | Select-Object -First 1 -ExpandProperty FullName
$env:ANDROID_HOME = "$root\sdk"
$env:ANDROID_USER_HOME = "$root\android-home"
$env:TEMP = "$root\tmp"
$env:TMP = "$root\tmp"
$sdkmanager = "$root\sdk\cmdline-tools\latest\bin\sdkmanager.bat"
& $sdkmanager --licenses
& $sdkmanager 'platform-tools' 'platforms;android-35' 'build-tools;35.0.0'
