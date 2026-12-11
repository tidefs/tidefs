(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Lia.

(* One Pool's serialized administrative root history. A creation allocates the
   next durable generation with the catalog entry. Rename and destroy keep
   advancing the Pool generation. Bounds and exact recovery of the selected
   root are adapter premises. No retired-id table is needed for this namespace. *)
Definition named_id (pool_namespace predecessor : nat) :=
  (pool_namespace, S predecessor).

Theorem newer_creation_cannot_reuse_id pool old next :
  old < next -> named_id pool old <> named_id pool next.
Proof. unfold named_id; intros H E; injection E; lia. Qed.

Definition recover_generation (predecessor : nat) (selected : bool) :=
  if selected then S predecessor else predecessor.

Theorem selected_create_cannot_reuse_id_on_retry pool previous :
  named_id pool previous <> named_id pool (recover_generation previous true).
Proof. apply newer_creation_cannot_reuse_id; simpl; lia. Qed.

Theorem no_named_id_is_reserved_root pool previous :
  named_id pool previous <> (0, 0).
Proof. discriminate. Qed.

Print Assumptions newer_creation_cannot_reuse_id.
Print Assumptions selected_create_cannot_reuse_id_on_retry.
Print Assumptions no_named_id_is_reserved_root.

(* The selected root commits both catalog and typed references. Denote the
   exact path lookup by [name], and the join by stable identity by [root].
   [visible] abstracts the active volume predicate in this committed catalog. *)
Section ExportLookup.
  Context {path bytes : Type}.
  Variable name : path -> option nat.
  Variable visible : nat -> bool.
  Variable root : nat -> option (nat * bytes).

  Definition resolve (requested : path) : option (nat * bytes) :=
    match name requested with
    | Some id =>
        if visible id then
          match root id with
          | Some (2, record) => Some (id, record)
          | _ => None
          end
        else None
    | None => None
    end.

  Theorem named_volume_uses_exact_typed_reference requested id record :
    resolve requested = Some (id, record) ->
    name requested = Some id /\ visible id = true /\ root id = Some (2, record).
  Proof.
    unfold resolve. destruct (name requested) as [n|]; [|discriminate].
    destruct (visible n) eqn:V; [|discriminate].
    destruct (root n) as [[tag r]|] eqn:R; [|discriminate].
    destruct tag as [|[|[|tag]]]; try discriminate.
    intro H. inversion H; subst. auto.
  Qed.
End ExportLookup.

Print Assumptions named_volume_uses_exact_typed_reference.
