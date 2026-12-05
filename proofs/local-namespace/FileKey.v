(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith.NArith Lists.List Lia.
Import ListNotations.
Local Open Scope N_scope.

(* Exactly eight little-endian bytes follow the file-object domain tag. *)
Definition file_tag : list N := [84;73;68;69;73;78;79;0].
Fixpoint capacity (width : nat) : N := match width with O => 1 | S w => 256 * capacity w end.
Fixpoint little (width : nat) (v : N) : list N := match width with
  | O => [] | S w => (v mod 256) :: little w (v / 256) end.
Fixpoint number (bytes : list N) : N := match bytes with
  | [] => 0 | b::rest => b + 256 * number rest end.
Lemma little_width w v : length (little w v) = w.
Proof. revert v; induction w; intros; cbn [little length]; auto. Qed.
Lemma little_bytes w v : Forall (fun b => b < 256) (little w v).
Proof. revert v; induction w; intro v; cbn [little]; constructor; [apply N.mod_lt; discriminate|apply IHw]. Qed.
Theorem little_round_trip w v : v < capacity w -> number (little w v) = v.
Proof.
  revert v; induction w; intros v B; [cbn [little number capacity] in *; lia|].
  change (v < 256 * capacity w) in B. cbn [little number]. rewrite IHw.
  - pose proof (N.div_mod v 256 ltac:(discriminate)); lia.
  - apply N.Div0.div_lt_upper_bound; exact B.
Qed.
Definition file_object i := file_tag ++ little 8 i.
Lemma u64_capacity : capacity 8 = 2^64. Proof. reflexivity. Qed.
Lemma object_width i : length (file_object i) = 16%nat.
Proof. unfold file_object; rewrite length_app,little_width; reflexivity. Qed.
Definition file_number obj := number (skipn (length file_tag) obj).
Theorem object_round_trip i : i < capacity 8 -> file_number (file_object i) = i.
Proof. intro H. unfold file_number,file_object. change (number (little 8 i) = i). apply little_round_trip,H. Qed.

(* Parametric constructor used both on wire values and on emitter operands.
   No child-media field supplies the expected dataset or inode. *)
Record key (D O V K A : Type) := Key {dataset : D; object : O; version : V; kind : K; ordinal : A}.
Arguments Key {D O V K A}. Arguments dataset {D O V K A}. Arguments object {D O V K A}.
Definition build {D I O V K A} (encode_object : I -> O) (d : D) (i : I) (v : V) (k : K) (a : A) :=
  Key d (encode_object i) v k a.
Section Ownership.
Context {D K : Type}.
Definition file_key := @build D N (list N) N K N file_object.
Definition owner_of (r : key D (list N) N K N) := (dataset r, file_number (object r)).
Theorem key_owner d i v k a : i < capacity 8 -> owner_of (file_key d i v k a) = (d,i).
Proof. intro H; unfold owner_of,file_key,build; cbn [object dataset]; rewrite object_round_trip; auto. Qed.
Theorem key_exact d i v k a d' i' v' k' a' : i < capacity 8 -> i' < capacity 8 ->
  file_key d i v k a = file_key d' i' v' k' a' <->
  d = d' /\ i = i' /\ v = v' /\ k = k' /\ a = a'.
Proof.
  intros Hi Hj. split.
  - intro E. pose proof (f_equal owner_of E) as Own. rewrite !key_owner in Own by assumption.
    unfold file_key,build in E; injection E; intuition congruence.
  - intros [-> [-> [-> [-> ->]]]]; reflexivity.
Qed.
(* Header agreement is a premise furnished by frame verification. No digest
   collision assumption is needed to distinguish these two owner fields. *)
Corollary foreign_key_rejected d i v k a d' i' v' k' a' : i < capacity 8 -> i' < capacity 8 ->
  (d,i) <> (d',i') -> file_key d i v k a <> file_key d' i' v' k' a'.
Proof. intros Hi Hj Ne E; apply Ne; pose proof (f_equal owner_of E) as G; rewrite !key_owner in G by assumption; exact G. Qed.
End Ownership.
