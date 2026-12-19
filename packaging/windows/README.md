# Windows libraries

DLLs listed in `libs.txt` are downloaded here by `scripts/fetch-windows-libs.sh`
(checksum-verified) and every `.dll` in this folder ships next to the `.exe`
(`scripts/package.sh`). The DLLs themselves are git-ignored; `libs.txt` with
URLs and SHA-256 sums is the record. Put each library's license in
`packaging/licenses/`.
