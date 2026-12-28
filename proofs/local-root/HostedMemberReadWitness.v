(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive Cut := Settled | Draft | Parked (ticket : nat).
Definition qualifies cut issuing posted old disjoint current retired :=
  current && negb retired &&
  match cut with
  | Settled => true
  | Draft => false
  | Parked live => Nat.eqb live issuing && posted && old && disjoint
  end.

Theorem no_draft_qualifies i p o d c r : qualifies Draft i p o d c r = false.
Proof. unfold qualifies. now rewrite andb_false_r. Qed.
Theorem old_ticket_cannot_qualify live issuing p o d c r :
  live <> issuing -> qualifies (Parked live) issuing p o d c r = false.
Proof. intros H. apply Nat.eqb_neq in H. unfold qualifies. rewrite H. now rewrite andb_false_r. Qed.
Theorem no_retired_pair cut i p o d c : qualifies cut i p o d c true = false.
Proof. unfold qualifies. simpl. destruct c; reflexivity. Qed.
Definition mirror_ready left right := left && right.
Theorem neither_mirror_leg_admits_alone left : mirror_ready left false = false.
Proof. apply andb_false_r. Qed.
Definition deliver qualified checksum := qualified && checksum.
Theorem delivery_needs_both q c : deliver q c = true -> q = true /\ c = true.
Proof. apply andb_true_iff. Qed.

(* One host turn may carry two separately leased ranges. There is no
   receipt or selection authority for the gap between them. *)
Module TwoRanges.
From Stdlib Require Import Lia.
Definition fits (a n b m cap : nat) :=
  (n + m <=? cap) && ((a + n <=? b) || (b + m <=? a)).
Definition read_at (a n b m i : nat) := if i <? n then a+i else b+(i-n).
Theorem no_gap a n b m cap i :
  fits a n b m cap = true -> i < n+m ->
  (a <= read_at a n b m i < a+n \/ b <= read_at a n b m i < b+m) /\ n+m <= cap.
Proof.
  unfold fits, read_at. rewrite andb_true_iff, Nat.leb_le.
  destruct (i <? n) eqn:E; [apply Nat.ltb_lt in E|apply Nat.ltb_ge in E]; lia.
Qed.
Theorem no_overlap a n b m cap :
  fits a n b m cap = true -> a+n <= b \/ b+m <= a.
Proof. unfold fits. rewrite andb_true_iff, orb_true_iff, !Nat.leb_le. tauto. Qed.
Definition authorize (parent names_child child receipt : bool) :=
  parent && names_child && child && receipt.
Theorem not_a_hint p h c r : authorize p h c r = true ->
  p = true /\ h = true /\ c = true /\ r = true.
Proof. unfold authorize. rewrite !andb_true_iff. tauto. Qed.
Print Assumptions no_gap.
Print Assumptions no_overlap.
Print Assumptions not_a_hint.
End TwoRanges.

(* Acquisition is against the captured generation. A selector may add
   disjoint records while a non-moving pin is held. Completion must then
   prove the SAME pair under a fresh stable cut, not acquire a new pin. *)
Module ReadContinuation.
Record pair := Pair { body : nat; receipt : nat }.
Definition admits (capture now : nat) := capture =? now.
Definition exact (bound actual : pair) :=
  (body bound =? body actual) && (receipt bound =? receipt actual).
Inductive purpose := Start | Continue | Sealed.
Definition access p capture before after held selected bound actual :=
  match p with
  | Start => admits capture before && held
  | Continue => held
  | Sealed => true
  end && (before =? after) && selected && exact bound actual.

Theorem add_disjoint capture now k : capture <> now ->
  access Start capture now now true true k k = false /\
  access Continue capture now now true true k k = true.
Proof.
  intros E. apply Nat.eqb_neq in E. unfold access, admits, exact.
  rewrite E, !Nat.eqb_refl. auto.
Qed.
Theorem no_new_authority p a b c h ok x y :
  access p a b c h ok x y = true ->
  b = c /\ ok = true /\ x = y /\ (p = Sealed \/ h = true).
Proof.
  unfold access, exact. rewrite !andb_true_iff, !Nat.eqb_eq.
  destruct x, y. simpl. intros [[[H E] S] [B R]]. subst.
  destruct p; simpl in H; auto. apply andb_true_iff in H. tauto.
Qed.

(* Only an authenticated edge of a freshly requalified root may
   supply a new child in a continuing pinned map walk. *)
Definition descend a b c held live anchor root named :=
  access Continue a b c held live anchor root && named.
Theorem edge_requires_anchor a b c h s x y n :
  descend a b c h s x y n = true ->
  x = y /\ b = c /\ h = true /\ s = true /\ n = true.
Proof.
  unfold descend. rewrite andb_true_iff. intros [H N].
  apply no_new_authority in H. destruct H as [? [? [? [H | H]]]]; [discriminate | auto].
Qed.
Print Assumptions add_disjoint.
Print Assumptions no_new_authority.
Print Assumptions edge_requires_anchor.
End ReadContinuation.
