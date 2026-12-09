# Third-Party Notices

## Ultimate Vocal Remover (UVR) and UVR-MDX-Net models

ytui's optional stemmed transitions download and use the
`UVR-MDX-NET-Inst_HQ_5.onnx` model from the public UVR model repository.

- Project: Ultimate Vocal Remover GUI
- Source: <https://github.com/Anjok07/ultimatevocalremovergui>
- Model repository: <https://github.com/TRvlvr/model_repo>
- License: MIT

The model is redistributed by the Ultimate Vocal Remover project under the MIT
license. ytui uses it as a separate, unmodified work and does not include the
model in its source tree or binaries; it is downloaded on demand and verified
against a pinned SHA-256 checksum. Ultimate Vocal Remover asks applications that
use its models to credit the project and its developers, so ytui names UVR and
links to the project here and in the README.

Model file: `UVR-MDX-NET-Inst_HQ_5.onnx`
SHA-256: `811cb24095d865763752310848b7ec86aeede0626cb05749ab35350e46897000`

## Open-Unmix (UMX-HQ)

ytui's vocal-activity analysis uses the UMX-HQ int8 ONNX export distributed with
BitChord.

- Project: Open-Unmix
- Source: <https://github.com/sigsep/open-unmix-pytorch>
- License: MIT
