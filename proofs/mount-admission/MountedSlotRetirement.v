(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The exclusive control lock excludes a cooperating ADD or numeric DEL
   from inspection through delete submission. Both FUSE and canonical
   exports in this class have no reconnect contract; they pin the sysfs
   directory under the control lock, before setup, through owner cleanup.
   Linux supplies state and tag; sysfs enumeration supplies only candidates.
   A privileged command outside the lock protocol is outside this model. *)
Inductive Custody := FreshOwned | Standalone | Delegated | LegacyLocal | Other.
Inductive Kernel := Dead | Live | Quiesced | FailIO | Unknown.
Inductive Window := Held | Released.
Inductive Carrier := FuseExport | CanonicalExport | NamedPool | Grant | Diagnostic.
Definition custody_of carrier :=
  match carrier with
  | FuseExport | CanonicalExport => FreshOwned
  | NamedPool => Standalone
  | Grant => Delegated
  | Diagnostic => LegacyLocal
  end.

(* [owner_holds = false] requires successful acquisition of the candidate
   slot lock. [exact] requires a readable reply with the same numeric ID. *)
Definition may_delete window exact custody state owner_holds :=
  match window, exact, custody, state, owner_holds with
  | Held, true, FreshOwned, Dead, false => true
  | _, _, _, _, _ => false
  end.

Theorem deletion_requires_exact_dead_unheld_fresh_slot w x c s h :
  may_delete w x c s h = true <->
    w = Held /\ x = true /\ c = FreshOwned /\ s = Dead /\ h = false.
Proof. destruct w, x, c, s, h; simpl; intuition discriminate. Qed.

Theorem held_slot_is_not_reapable carrier w x s :
  may_delete w x (custody_of carrier) s true = false.
Proof. now destruct carrier, w, x, s. Qed.

Theorem only_fresh_exports_are_reapable carrier w x s h :
  may_delete w x (custody_of carrier) s h = true ->
    carrier = FuseExport \/ carrier = CanonicalExport.
Proof. destruct carrier, w, x, s, h; simpl; intuition discriminate. Qed.

Theorem unheld_dead_fresh_export_is_eligible carrier :
  carrier = FuseExport \/ carrier = CanonicalExport ->
  may_delete Held true (custody_of carrier) Dead false = true.
Proof. now intros [-> | ->]. Qed.

Definition can_reassign w := match w with Held => false | Released => true end.
Theorem no_cooperating_reassignment_during_delete w x c s h :
  may_delete w x c s h = true -> can_reassign w = false.
Proof. destruct w; simpl; intuition discriminate. Qed.

(* Eligibility authorizes the asynchronous submit, not immediate number reuse.
   The kernel still controls when references to the retired slot are released. *)
Print Assumptions deletion_requires_exact_dead_unheld_fresh_slot.
Print Assumptions held_slot_is_not_reapable.
Print Assumptions only_fresh_exports_are_reapable.
Print Assumptions unheld_dead_fresh_export_is_eligible.
Print Assumptions no_cooperating_reassignment_during_delete.
