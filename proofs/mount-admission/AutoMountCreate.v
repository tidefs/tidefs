(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* This is admission to side effects, not a proof of later mount success.
   available comes from the same compiled Pool policy check as mount. *)
Inductive mode := Mount | Exported.
Inductive decision := Refuse | Create (automatic : bool).
Definition admit (requested : mode) (available : bool) :=
  match requested with
  | Exported => Create false
  | Mount => if available then Create true else Refuse
  end.

Inductive next : decision -> bool -> bool -> Prop :=
| SideEffectFreeRefusal : next Refuse false false
| CreateMembers automatic : next (Create automatic) automatic true.

Theorem unavailable_mount_has_no_create_effects mount_started members_written :
  next (admit Mount false) mount_started members_written ->
  mount_started = false /\ members_written = false.
Proof. simpl; intros H; inversion H; auto. Qed.

Theorem exported_creation_does_not_require_mount_support available :
  next (admit Exported available) false true.
Proof. constructor. Qed.
