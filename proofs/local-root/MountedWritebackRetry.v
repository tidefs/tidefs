(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.

(* One mounted owner, after accepting an inode version and its bytes.
   Immutable preparation may create unreachable Pool objects. It does not
   publish the filesystem root. Media and the root barrier are not modeled. *)
Record mounted := {
  root_version : nat;
  accepted_version : nat;
  materialized : bool;
}.

Definition prepare (success : bool) (s : mounted) : mounted :=
  if success then
    {| root_version := root_version s; accepted_version := accepted_version s;
       materialized := true |}
  else s.

Theorem refused_preparation_retains_the_accepted_owner s : prepare false s = s.
Proof. reflexivity. Qed.

Theorem preparation_cannot_change_root success s :
  root_version (prepare success s) = root_version s.
Proof. destruct success; reflexivity. Qed.

Theorem retry_materializes_the_exact_accepted_version s :
  accepted_version (prepare true (prepare false s)) = accepted_version s /\
  materialized (prepare true (prepare false s)) = true.
Proof. split; reflexivity. Qed.
