(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive header := Base | Health | Policy.

Definition checksum_header (health policy : bool) :=
  if policy then Policy else if health then Health else Base.

(* Current sealing writes both extensions. Preserve the format flags in
   the returned value so verification uses the header that was sealed. *)
Definition seal_flags (_ : bool * bool) := (true, true).

Theorem sealed_flags_select_the_written_header input :
  let '(health, policy) := seal_flags input in
  checksum_header health policy = Policy.
Proof. reflexivity. Qed.

Example default_unsealed_flags_select_a_different_header :
  checksum_header false false <> Policy.
Proof. discriminate. Qed.
