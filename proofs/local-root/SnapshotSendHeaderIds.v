(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* The decoder distinguishes absence from malformed syntax. Export can
   proceed only after both optional identities have been resolved. *)
Inductive input (Id : Type) :=
  | Omitted
  | Malformed
  | Valid (value : Id).
Arguments Omitted {Id}.
Arguments Malformed {Id}.
Arguments Valid {Id} _.

Definition resolve {Id : Type} (zero : Id) (arg : input Id) : option Id :=
  match arg with
  | Omitted => Some zero
  | Malformed => None
  | Valid value => Some value
  end.

Definition prepare {Id : Type} (zero : Id) (pool dataset : input Id) :=
  match resolve zero pool, resolve zero dataset with
  | Some pool_id, Some dataset_id => Some (pool_id, dataset_id)
  | _, _ => None
  end.

Theorem malformed_never_produces_a_header {Id : Type} (zero : Id) other :
  prepare zero Malformed other = None /\ prepare zero other Malformed = None.
Proof. destruct other; split; reflexivity. Qed.

Theorem valid_ids_are_preserved {Id : Type} (zero pool dataset : Id) :
  prepare zero (Valid pool) (Valid dataset) = Some (pool, dataset).
Proof. reflexivity. Qed.

Theorem omission_uses_the_default {Id : Type} (zero : Id) :
  prepare zero Omitted Omitted = Some (zero, zero).
Proof. reflexivity. Qed.

(* VFSSEND1 cannot record either identity. Accepting a supplied identity
   would silently discard it, even when that identity is well formed. *)
Definition admits_id_options {Id : Type} (v2 : bool) (pool dataset : input Id) : bool :=
  if v2 then true else
    match pool, dataset with
    | Omitted, Omitted => true
    | _, _ => false
    end.

Theorem v1_admission_requires_omission {Id : Type} (pool dataset : input Id) :
  admits_id_options false pool dataset = true <-> pool = Omitted /\ dataset = Omitted.
Proof. destruct pool, dataset; simpl; intuition discriminate. Qed.

Theorem v2_admits_id_options_for_decoding {Id : Type} (pool dataset : input Id) :
  admits_id_options true pool dataset = true.
Proof. reflexivity. Qed.
