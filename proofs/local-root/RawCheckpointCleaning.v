(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Require Import RawCheckpointWindow RawCheckpointActivation.

(* The relocation does not issue a new birth or change its content identity.
   The member I/O boundary must verify that the destination actually contains
   this identity before publication. Exact address holds do not move. *)
Record location := { birth : nat; digest : nat; extent_at : extent }.
Definition relocate (held : bool) (dest : extent) (src : location) :=
  if held then src else {| birth := birth src; digest := digest src; extent_at := dest |}.

Theorem relocation_preserves_birth_and_digest h dest src :
  birth (relocate h dest src) = birth src /\ digest (relocate h dest src) = digest src.
Proof. destruct h; now split. Qed.

Theorem exact_address_hold_stays_put dest src :
  relocate true dest src = src.
Proof. reflexivity. Qed.

Theorem staging_cannot_damage_predecessor sources staging x :
  avoids sources staging -> covers staging x ->
  ~ exists old, In old sources /\ covers old x.
Proof. exact (reserve_preserves_predecessor sources staging x). Qed.
