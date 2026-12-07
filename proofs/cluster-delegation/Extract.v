(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Extraction ExtrOcamlBasic ExtrOcamlNatInt.
Require Import Holder Reservations.
Set Extraction Output Directory ".".
Extraction "holder.ml" initial offer recall begin_use end_use can_return empty acquire start_recall returned.
