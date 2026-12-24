    # Windows does not overwrite a running program but lets it be renamed, so an update
    # works while the daemon runs (#693). A later update deletes the renamed file.
    Get-ChildItem -Path "$dest_dir" -Filter "$installed_file.*.old" | Remove-Item -Force -ErrorAction SilentlyContinue
    $current = Join-Path "$dest_dir" "$installed_file"
    $old = $null
    if (Test-Path -LiteralPath "$current") {
      $old = "$current.$([guid]::NewGuid().ToString('N')).old"
      Move-Item -LiteralPath "$current" -Destination "$old" -ErrorAction Stop
    }
    try {
      Copy-Item "$bin_path" -Destination "$dest_dir" -ErrorAction Stop
    } catch {
      if ($old) { Move-Item -LiteralPath "$old" -Destination "$current" -Force -ErrorAction Stop }
      throw
    }
    if ($old) { Remove-Item -LiteralPath "$old" -Force -ErrorAction SilentlyContinue }
