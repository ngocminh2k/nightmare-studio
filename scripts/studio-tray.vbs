' Double-click to start Nightmare Studio in the system tray (no terminal window).
Dim fso, dir, ps
Set fso = CreateObject("Scripting.FileSystemObject")
dir = fso.GetParentFolderName(WScript.ScriptFullName)
ps = "powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File """ & dir & "\studio-tray.ps1"""
CreateObject("WScript.Shell").Run ps, 0, False
