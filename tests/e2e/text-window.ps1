# A plain white window with known text, some of it personal data, for the redaction check.
#   powershell -File text-window.ps1 <x> <y> <width> <height>     (physical pixels)
param([int]$X = 160, [int]$Y = 560, [int]$W = 700, [int]$H = 260)
Add-Type @'
using System.Runtime.InteropServices;
public static class Dpi { [DllImport("user32.dll")] public static extern bool SetProcessDPIAware(); }
'@
[void][Dpi]::SetProcessDPIAware()
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$form = New-Object System.Windows.Forms.Form
$form.Text = 'Snipa test text'
$form.FormBorderStyle = 'None'
$form.StartPosition = 'Manual'
$form.ShowInTaskbar = $false
$form.TopMost = $true
$form.BackColor = [System.Drawing.Color]::White
$form.Location = New-Object System.Drawing.Point($X, $Y)
$form.Size = New-Object System.Drawing.Size($W, $H)
$label = New-Object System.Windows.Forms.Label
$label.Dock = 'Fill'
$label.Padding = New-Object System.Windows.Forms.Padding(24)
$label.ForeColor = [System.Drawing.Color]::Black
$label.Font = New-Object System.Drawing.Font('Segoe UI', 15)
$label.Text = "Quarterly report draft`nContact: jane.doe@example.com`nPhone: (415) 555-0134`nCard: 4012 8888 8888 1881`nThanks for reading"
$form.Controls.Add($label)
[System.Windows.Forms.Application]::Run($form)
