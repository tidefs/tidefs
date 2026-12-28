(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive row := Waiting (revision version : nat) | Joined (version : nat).
Definition observed (r : row) (claim : option nat) (version : nat) :=
  match r, claim with
  | Waiting original v, Some current => (original =? current) && (v =? version)
  | Joined v, None => v =? version
  | _, _ => false
  end.

Theorem no_missing_waiting claim version live : observed (Waiting claim version) None live = false.
Proof. reflexivity. Qed.

Theorem no_replacement claim other version live :
  observed (Waiting claim version) (Some other) live = true -> claim = other.
Proof. simpl. rewrite andb_true_iff, Nat.eqb_eq. intuition. Qed.

Inductive duty := Unstarted | Owed | Verified.
Definition join (_ : duty) := Owed.
Definition abandon (d : duty) := d.
Definition complete (_ : duty) := Verified.

Theorem abandon_after_join d : abandon (join d) = Owed.
Proof. reflexivity. Qed.

(* The executor must possess the same dataset turn as the active drain. *)
Definition allowed (active offered : option nat) :=
  match active, offered with
  | None, _ => true
  | Some expected, Some actual => expected =? actual
  | Some _, None => false
  end.

Theorem no_unowned_edit ticket : allowed (Some ticket) None = false.
Proof. reflexivity. Qed.

Theorem exact_drain_edit ticket : allowed (Some ticket) (Some ticket) = true.
Proof. apply Nat.eqb_refl. Qed.

(* An exact placement can be bound or settled as obsolete. A failed bind
   never turns the spent placement into another attempt at the old price. *)
Inductive settlement := Refused | Obsolete | Bound | Lost.
Definition may_retry_old result := match result with Refused => true | _ => false end.
Theorem failed_binding_is_not_refusal : may_retry_old Lost = false.
Proof. reflexivity. Qed.
