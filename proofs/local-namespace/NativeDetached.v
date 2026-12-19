(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

(* The adapter holds the inode and the mount I/O mutex. Last-link removal
   (or displacement by rename) has already published its durable graph;
   an absent name or a corrupted graph alone is not evidence of detachment.
   A detached source is either the fully verified immutable pin or private
   bytes installed under the same mutex. Kernel inode lifetime supplies the
   reference count; this model does not prove Linux VFS lifetime. *)
Inductive route := Refuse | PublishLinked | ReplacePin.
Definition select (live linked source_ok : bool) : route :=
  if live then if linked then PublishLinked
               else if source_ok then ReplacePin else Refuse
  else Refuse.

Theorem no_fenced_edit linked source_ok : select false linked source_ok = Refuse.
Proof. reflexivity. Qed.
Theorem linked_still_uses_writer source_ok : select true true source_ok = PublishLinked.
Proof. reflexivity. Qed.
Theorem detached_requires_source source_ok :
  select true false source_ok = ReplacePin <-> source_ok = true.
Proof. destruct source_ok; cbn; intuition discriminate. Qed.

Section Lifetime.
Context {Data Graph : Type}.
(* Graph includes a retained snapshot (if any), durable namespace and free
   frontier. Pin identity is a birth number, not a pathname or table index. *)
Record state := view { durable : Graph; pin : option (nat * Data) }.
Definition observe (s : state) (birth : nat) : option Data :=
  match pin s with
  | Some (owner, bytes) => if Nat.eqb birth owner then Some bytes else None
  | None => None
  end.
Definition replace (s : state) (birth : nat) (source_ok ready : bool) (bytes : Data) : state :=
  match observe s birth with
  | Some _ => if source_ok && ready then view (durable s) (Some (birth, bytes)) else s
  | None => s
  end.
Definition evict (s : state) (held : bool) :=
  if held then s else view (durable s) None.
Definition cold (s : state) := evict s false.

Theorem refused_keeps_pin s birth ok ready bytes :
  (ok = false \/ ready = false) -> replace s birth ok ready bytes = s.
Proof.
  intros [NoSource | NoRoom]; unfold replace; destruct (observe s birth);
    rewrite ?NoSource, ?NoRoom; destruct ok; reflexivity.
Qed.
Theorem same_birth_sees_edit s birth old bytes :
  observe s birth = Some old -> observe (replace s birth true true bytes) birth = Some bytes.
Proof. intros E; unfold replace; rewrite E; cbn; now rewrite Nat.eqb_refl. Qed.
Theorem different_birth_unchanged s birth other bytes ok ready :
  birth <> other -> observe (replace s birth ok ready bytes) other = observe s other.
Proof.
  intros Distinct. destruct s as [g [[owner old]|]]; unfold replace, observe; cbn;
    [|reflexivity].
  destruct (Nat.eqb_spec birth owner) as [->|NE]; cbn.
  - assert (E : (other =? owner) = false) by (apply Nat.eqb_neq; congruence).
    destruct (ok && ready); cbn; now rewrite E.
  - reflexivity.
Qed.
Theorem detached_edit_is_not_a_publication s birth ok ready bytes :
  durable (replace s birth ok ready bytes) = durable s.
Proof. unfold replace; destruct (observe s birth), (ok && ready); reflexivity. Qed.
Theorem crash_does_not_restore_pin_edit s birth ok ready bytes :
  cold (replace s birth ok ready bytes) = cold s.
Proof. unfold cold, evict. now rewrite detached_edit_is_not_a_publication. Qed.
Theorem last_reference_releases_private_bytes s : pin (evict s false) = None.
Proof. reflexivity. Qed.
Theorem retained_reference_blocks_eviction s : evict s true = s.
Proof. reflexivity. Qed.
End Lifetime.

(* The ordinary mount can only pin the checkpointed bytes on its first
   last-link transition. A pending range requires a separate transition.
   Publication result below includes both normal selector readbacks and the
   installed-state verification. A selected-but-unverified publication can
   leave the cold root changed; the live caller must never install the pin. *)
Inductive outcome := Unchanged | Confirmed | Uncertain.
Record last_unlink := removal {
  predecessor : nat;
  successor : nat;
  detached_birth : nat;
  held_charge : nat;
  pin_charge : nat;
}.
Definition room (existing extra budget : nat) := Nat.leb (existing + extra) budget.
Definition install_pin (r : last_unlink) (pending : bool) (budget : nat)
    (confirmed : outcome) : option (nat * nat) :=
  if pending || negb (room (held_charge r) (pin_charge r) budget) then None
  else match confirmed with
       | Confirmed => Some (successor r, detached_birth r)
       | _ => None
       end.

Theorem ordinary_pending_does_not_detach r budget status :
  install_pin r true budget status = None.
Proof. reflexivity. Qed.

Theorem ordinary_pin_requires_confirmed_clean_removal r pending budget status selected birth :
  install_pin r pending budget status = Some (selected, birth) ->
  pending = false /\ status = Confirmed /\ selected = successor r /\
  birth = detached_birth r /\ held_charge r + pin_charge r <= budget.
Proof.
  unfold install_pin, room.
  destruct pending, (held_charge r + pin_charge r <=? budget) eqn:B, status;
    cbn; try discriminate.
  intros H; inversion H; subst. apply Nat.leb_le in B. repeat split; assumption || reflexivity.
Qed.

(* The first editable backing can coexist with the immutable pin while it
   is filled. A later reallocation also reserves its temporary full charge.
   Truncating within capacity changes logical EOF but keeps that charge. *)
Definition edit_charge (all old new budget : nat) : option nat :=
  if Nat.leb old all && room all new budget then Some (all - old + new) else None.

Theorem ordinary_edit_charges_peak all old new budget total :
  edit_charge all old new budget = Some total ->
  all + new <= budget /\ total + old = all + new.
Proof.
  unfold edit_charge, room. destruct (old <=? all) eqn:A, (all + new <=? budget) eqn:B;
    cbn; try discriminate.
  intros H; inversion H; subst. apply Nat.leb_le in A, B.
  split; [exact B|]. rewrite <- Nat.add_assoc, (Nat.add_comm new old), Nat.add_assoc. now rewrite Nat.sub_add.
Qed.
