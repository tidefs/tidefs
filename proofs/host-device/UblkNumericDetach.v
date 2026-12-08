(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* Numeric cleanup has neither Pool close authority nor quorum authority.
   A new local or delegated owner sets its tag in the allocation command,
   before the slot can be observed. The same control inode excludes the
   cooperating tagged allocator during classification and deletion. Raw
   privileged kernel mutations and starts of legacy untagged slots during
   that interval are outside this model. *)
Inductive Tag := Untagged | Local | Delegated | Other.
Inductive Phase := Dead | Live | Quiesced | FailIO | Unknown.
Inductive Decision := RemoveSlot | Refuse.

Definition numeric_detach (info : option (Tag * Phase)) : Decision :=
  match info with
  | Some (Untagged, Dead) => RemoveSlot
  | _ => Refuse
  end.

Definition slot_after (info : option (Tag * Phase)) : option (Tag * Phase) :=
  match numeric_detach info with RemoveSlot => None | Refuse => info end.

Theorem only_dead_untagged info :
  numeric_detach info = RemoveSlot <-> info = Some (Untagged, Dead).
Proof. destruct info as [[tag phase]|]; [destruct tag, phase|]; simpl; split; intro H; try reflexivity; discriminate H. Qed.

Theorem preserve_local phase : slot_after (Some (Local, phase)) = Some (Local, phase).
Proof. reflexivity. Qed.

Theorem preserve_delegated phase :
  slot_after (Some (Delegated, phase)) = Some (Delegated, phase).
Proof. reflexivity. Qed.

Theorem preserve_running tag : slot_after (Some (tag, Live)) = Some (tag, Live).
Proof. destruct tag; reflexivity. Qed.

Theorem preserve_recoverable tag :
  slot_after (Some (tag, Quiesced)) = Some (tag, Quiesced).
Proof. destruct tag; reflexivity. Qed.

Theorem unknown_or_unreadable_is_not_cleanup info :
  (info = None \/ exists tag, info = Some (tag, Unknown)) -> numeric_detach info = Refuse.
Proof. intros [-> | [tag ->]]; [reflexivity | destruct tag; reflexivity]. Qed.

(* There is intentionally no transition for clean Pool export, no Linux
   open-count oracle, and no claim that a successful DEL_DEV is an fsync. *)
Print Assumptions only_dead_untagged.
Print Assumptions preserve_local.
Print Assumptions preserve_delegated.
Print Assumptions preserve_running.
Print Assumptions preserve_recoverable.
Print Assumptions unknown_or_unreadable_is_not_cleanup.
