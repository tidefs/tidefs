(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The adapter selects one authority for the whole mount at INIT. Guest
   and fixed-reader policies already use kernel locks; opting out of the
   remote capability bits does not opt a writable handle out of FLUSH. *)
Definition remote_lock_caps guest ordinary_local fixed_reader :=
  negb (guest || ordinary_local || fixed_reader).

Theorem local_linux_does_not_request_either_remote_lock ordinary_fixed :
  remote_lock_caps false true ordinary_fixed = false.
Proof. reflexivity. Qed.

Theorem other_carriers_keep_their_lock_caps guest fixed_reader :
  remote_lock_caps guest false fixed_reader = negb (guest || fixed_reader).
Proof. destruct guest; reflexivity. Qed.

(* One inode, exclusive holders only. The kernel supplies two families
   and their real owner identities; this model checks their independence
   and the two close boundaries, not Linux's range or waiter algorithms. *)
Inductive family := Flock | Posix.
Definition locks := (bool * bool)%type.
Definition held (kind : family) (s : locks) :=
  match kind with Flock => fst s | Posix => snd s end.
Definition install (kind : family) (s : locks) : locks :=
  match kind with Flock => (true, snd s) | Posix => (fst s, true) end.
Definition close (last_description_ref : bool) (s : locks) : locks :=
  (fst s && negb last_description_ref, false).

Theorem cross_family_does_not_block kind other s :
  kind <> other -> held other (install kind s) = held other s.
Proof. now destruct kind, other. Qed.

Theorem same_family_is_exclusive kind s : held kind (install kind s) = true.
Proof. now destruct kind. Qed.

Theorem dup_close_keeps_flock_until_final_close s :
  held Flock (close false s) = held Flock s /\
  held Flock (close true s) = false.
Proof. simpl; now destruct (fst s). Qed.

Theorem any_close_releases_own_posix_locks last_ref s :
  held Posix (close last_ref s) = false.
Proof. reflexivity. Qed.

Print Assumptions local_linux_does_not_request_either_remote_lock.
Print Assumptions other_carriers_keep_their_lock_caps.
Print Assumptions cross_family_does_not_block.
Print Assumptions same_family_is_exclusive.
Print Assumptions dup_close_keeps_flock_until_final_close.
Print Assumptions any_close_releases_own_posix_locks.
