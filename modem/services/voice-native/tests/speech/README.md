# Speech parameter fixture

All values in these files are invented. Only the file names, element names and
category paths are those that the program has to read. Nothing here was copied
from a phone.

The sums in `src/speech_tests.rs` belong to the blocks that the parameter
library of the phone's own software (version 3.0) built from exactly these
files, run on a PC under qemu-aarch64. A difference there means that the
layout written by `src/speech.rs` is no longer the one the modem reads.

`blocks_equal_the_original_library` compares every byte with such blocks. Set
`A22X_AUDIO_PARAM` to a directory with parameter files and `A22X_AUDIO_BLOCKS`
to one with the four blocks (`ear`, `speaker`, `headset`, `headphones`, volume
step 7, built in this order by one process) and run it with `--ignored`.
