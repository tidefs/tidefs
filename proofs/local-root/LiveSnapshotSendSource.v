(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

(* This applies to local file sends, under the mount registry lock. A
   registered root takes precedence: an invisible one is not a fallback. *)
Definition root := 0.

Definition select_source (registered_root : option bool)
    (initial : nat) (initial_visible : bool) : option nat :=
  match registered_root with
  | Some true => Some root
  | Some false => None
  | None => if initial_visible && Nat.eqb initial root then Some root else None
  end.

Theorem local_stream_uses_only_the_root registered initial visible source :
  select_source registered initial visible = Some source -> source = root.
Proof.
  destruct registered as [[]|]; unfold select_source;
    try destruct (visible && Nat.eqb initial root); congruence.
Qed.

Theorem attached_root_supersedes_a_named_initial_mount initial visible :
  select_source (Some true) initial visible = Some root.
Proof. reflexivity. Qed.

Theorem covered_root_does_not_fall_back initial visible :
  select_source (Some false) initial visible = None.
Proof. reflexivity. Qed.

Theorem visible_initial_mount_is_admitted_only_at_root initial :
  select_source None initial true = Some root <-> initial = root.
Proof.
  unfold select_source; cbn. rewrite <- Nat.eqb_eq. destruct (Nat.eqb initial root); intuition congruence.
Qed.

Print Assumptions local_stream_uses_only_the_root.
Print Assumptions attached_root_supersedes_a_named_initial_mount.
Print Assumptions covered_root_does_not_fall_back.
Print Assumptions visible_initial_mount_is_admitted_only_at_root.
