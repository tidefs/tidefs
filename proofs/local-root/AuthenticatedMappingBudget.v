(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia NArith.NArith.

(* Trial geometry for one raw member. The authenticated page context is
   stored once. The present-slot bitmap determines each row's ordinal. *)
Definition page_limit := 4096.
Definition raw_envelope := 96 + 16 + 112.
Definition page_context :=
  16 + (* marker, kind, level, flags and count *)
  16 + 8 + 8 + 16 + (* Pool GUID, Pool incarnation, topology, member GUID *)
  16 + 8 + 8 + (* dataset, inode, inode incarnation *)
  8 + 8 + 8 + 8. (* logical base, chunk size, slot bitmap, reserved *)
Definition reference_bytes :=
  32 + (* raw object key *)
  8 + 8 + 8 + (* physical offset, allocation birth, raw record sequence *)
  4 + 4 + (* frame length, stored payload length *)
  8 + 32. (* raw checksum, expected payload digest *)
Definition framed_bytes count := raw_envelope + page_context + count * reference_bytes.

Theorem one_frame_covers_the_trial_fanout count :
  count <= 32 -> framed_bytes count <= page_limit.
Proof. unfold framed_bytes, raw_envelope, page_context, reference_bytes, page_limit. lia. Qed.

Example full_leaf_or_parent_frame : framed_bytes 32 = 3680.
Proof. reflexivity. Qed.

Example uncompressed_fanout_64_does_not_fit :
  framed_bytes 64 = 7 * 1000 + 8 /\ page_limit < framed_bytes 64.
Proof. split; [reflexivity |].
  unfold framed_bytes, raw_envelope, page_context, reference_bytes, page_limit. lia.
Qed.

(* One parent covers only 128 MiB at the trial fanout. The dense 256 MiB
   fixture needs two parent levels, not the one assumed at fanout 64. *)
Example dense_fixture_needs_two_parent_levels :
  (4 * 32 < 256 <= 4 * 32 ^ 2)%N.
Proof. split; [reflexivity | vm_compute; discriminate]. Qed.

(* Recalculate depth rather than budgeting the rejected 64-way fanout.
   These powers are theoretical coverage, not representable span fields. *)
Example depth_nine_covers_but_eight_does_not :
  (2 ^ 22 * 32 ^ 8 < 2 ^ 64 <= 2 ^ 22 * 32 ^ 9)%N.
Proof. split; [reflexivity | vm_compute; discriminate]. Qed.

Example three_deep_walks_fit_the_revised_byte_budget :
  (3 * (9 + 1) * 4096 = 122880)%N.
Proof. reflexivity. Qed.
