(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* One slot belongs to a single imported Pool. It cannot be serialized or
   moved to a new import. These identities name already selected state;
   equality does not authenticate bytes read from the member. *)
Record Selection := selected {
  dataset : nat;
  view : nat;
  inode : nat;
  inode_birth : nat;
  data_version : nat;
  size : nat;
  payload : nat;
  receipt : nat;
}.

Definition matches (a b : Selection) :=
  (dataset a =? dataset b) && (view a =? view b) &&
  (inode a =? inode b) && (inode_birth a =? inode_birth b) &&
  (data_version a =? data_version b) && (size a =? size b) &&
  (payload a =? payload b) && (receipt a =? receipt b).

Lemma matches_exact : forall a b, matches a b = true -> a = b.
Proof.
  intros [ad av ai ag atv az ap ar] [bd bv bi bg bt bz bp br].
  unfold matches; cbn. repeat rewrite andb_true_iff.
  repeat rewrite Nat.eqb_eq. intros [[[[[[[Hd Hv] Hi] Hg] Ht] Hz] Hp] Hr]. now subst.
Qed.

Definition retain cap charge exact_verified current_direct chunked admitted (key : Selection) :=
  if exact_verified && current_direct && chunked && (charge <=? cap) && admitted
  then Some (key, charge) else None.

Theorem retained_is_verified_and_bounded : forall cap charge exact direct chunked admitted key,
  retain cap charge exact direct chunked admitted key = Some (key, charge) ->
  exact = true /\ direct = true /\ chunked = true /\ charge <= cap /\ admitted = true.
Proof.
  intros. unfold retain in H.
  destruct (exact && direct && chunked && (charge <=? cap) && admitted) eqn:E; try discriminate.
  repeat rewrite andb_true_iff in E. destruct E as [[[[Ha Hb] Hc] Hcap] Hadmitted].
  apply Nat.leb_le in Hcap. intuition.
Qed.

Theorem refused_charge_leaves_no_retained_manifest : forall cap charge exact direct chunked key,
  retain cap charge exact direct chunked false key = None.
Proof. intros. unfold retain. now rewrite andb_false_r. Qed.

Definition reusable readonly clean (current : option Selection) (slot : option (Selection * nat)) :=
  match current, slot with
  | Some a, Some (b, _) => readonly && clean && matches a b
  | _, _ => false
  end.

Theorem reuse_requires_exact_selection : forall a b charge readonly clean,
  reusable readonly clean (Some a) (Some (b, charge)) = true ->
  a = b /\ readonly = true /\ clean = true.
Proof.
  intros. cbn in H. repeat rewrite andb_true_iff in H.
  destruct H as [[Hr Hc] E]. apply matches_exact in E. auto.
Qed.

(* Chunk verification remains an independent obligation. Filesystem EOF and
   holes are determined by the selected view and its verified layout. *)
Definition body_reply use_retained body_verified := use_retained && body_verified.
Theorem bad_body_denies_retained_reply : forall reuse, body_reply reuse false = false.
Proof. intros []; reflexivity. Qed.

Print Assumptions retained_is_verified_and_bounded.
Print Assumptions refused_charge_leaves_no_retained_manifest.
Print Assumptions reuse_requires_exact_selection.
Print Assumptions bad_body_denies_retained_reply.

(* The buffered worker shares the existing pin and entry. A read-only
   open does not let the worker skip receipt or payload verification. *)
Definition fixed_buffered_manifest_reply fixed clean current slot body_verified :=
  body_reply (reusable fixed clean current slot) body_verified.

Theorem fixed_buffered_manifest_reply_uses_exact_pin a b charge fixed clean body_verified :
  fixed_buffered_manifest_reply fixed clean (Some a) (Some (b, charge)) body_verified = true ->
  a = b /\ fixed = true /\ clean = true /\ body_verified = true.
Proof.
  unfold fixed_buffered_manifest_reply, body_reply.
  rewrite andb_true_iff. intros [Read Body].
  apply reuse_requires_exact_selection in Read. intuition.
Qed.

Print Assumptions fixed_buffered_manifest_reply_uses_exact_pin.

(* The owner observes the charge carried by its actual slot. The governor
   snapshot comes from the same owner turn; a slot cannot change partitions
   between the two observations. *)
Definition manifest_charge (slot : option (Selection * nat)) :=
  match slot with
  | Some (key, bytes) => Some (dataset key, bytes)
  | None => None
  end.

Definition manifest_partition_charge slot partition :=
  match manifest_charge slot with
  | Some (owner, bytes) => if owner =? partition then bytes else 0
  | None => 0
  end.

Theorem no_manifest_charge_without_slot partition :
  manifest_partition_charge None partition = 0.
Proof. reflexivity. Qed.

Theorem retained_charge_belongs_to_selected_dataset key bytes partition :
  manifest_partition_charge (Some (key, bytes)) partition <> 0 ->
  partition = dataset key /\ manifest_partition_charge (Some (key, bytes)) partition = bytes.
Proof.
  cbn. destruct (dataset key =? partition) eqn:E; [|congruence].
  apply Nat.eqb_eq in E. auto.
Qed.

Theorem manifest_charge_does_not_add_to_governor key bytes other :
  manifest_partition_charge (Some (key, bytes)) (dataset key) <= bytes + other.
Proof. cbn. rewrite Nat.eqb_refl. apply Nat.le_add_r. Qed.

Print Assumptions no_manifest_charge_without_slot.
Print Assumptions retained_charge_belongs_to_selected_dataset.
Print Assumptions manifest_charge_does_not_add_to_governor.
