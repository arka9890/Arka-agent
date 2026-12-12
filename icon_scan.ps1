$ErrorActionPreference = "Stop"
$root = "C:\Users\Dien\AppData\Roaming\sessions\e73e911c-961e-46f5-9060-6179c4356f88\Arka-agent\crates\arka-desktop\src"
$report = New-Object System.Collections.Generic.List[string]
Get-ChildItem -Path $root -Recurse -Filter *.rs | ForEach-Object {
    $rel = $_.FullName.Substring($root.Length + 1)
    $lines = [System.IO.File]::ReadAllLines($_.FullName)
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        foreach ($ch in $line.ToCharArray()) {
            $code = [int]$ch
            if ($code -gt 0x7E) {
                $report.Add(("{0}:{1}  U+{2:X4}  {3}" -f $rel, ($i + 1), $code, ([string]$ch)))
            }
        }
    }
}
$report | Group-Object { ($_ -split '\s+')[2] } | Sort-Object Count -Descending | ForEach-Object {
    $report.Add("")
    $report.Add(("COUNT {0} => {1}" -f $_.Count, $_.Name))
    $_.Group | Select-Object -First 6 | ForEach-Object { $report.Add("   " + $_) }
}
[System.IO.File]::WriteAllLines("C:\Users\Dien\AppData\Roaming\sessions\e73e911c-961e-46f5-9060-6179c4356f88\Arka-agent\icon_scan_report.txt", $report, [System.Text.UTF8Encoding]::new($false))
Write-Output ("DONE total={0}" -f $report.Count)
