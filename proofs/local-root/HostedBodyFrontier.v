(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One funded body may take the current append tail while a disjoint body
   occupies a gap outside the selected replay window. Never stage a pending
   frame after a hole within the selected window. Neither installs a root. *)
Record Budget := Paid { member : nat; own : nat; others : nat; reserve : nat }.
Definition funded b := own b + others b + reserve b <= member b.
Definition after b bytes := Paid (member b - bytes) (own b - bytes) (others b) (reserve b).
Theorem spends_only_own b bytes : funded b -> bytes <= own b -> funded (after b bytes).
Proof. unfold funded, after. simpl. lia. Qed.
Record Window := Span { start : nat; frontier : nat; limit : nat }.
Definition contiguous w at_byte bytes := start w <= at_byte /\ at_byte = frontier w /\ at_byte + bytes <= limit w.
Definition disjoint w at_byte bytes := at_byte + bytes <= start w \/ limit w <= at_byte.
Theorem no_interference w a b n m : contiguous w a n -> disjoint w b m -> a+n <= b \/ b+m <= a.
Proof. unfold contiguous, disjoint. lia. Qed.
Inductive Completion := Wait | Error | Exact.
Definition join (old root through : nat) c :=
  match c with Wait => Some (old, root) | Error => None | Exact => Some (through, root) end.
Theorem no_canonical_advance old root through c cursor selected :
  join old root through c = Some (cursor, selected) -> selected = root.
Proof. destruct c; simpl; congruence. Qed.
Print Assumptions spends_only_own.
Print Assumptions no_interference.
Print Assumptions no_canonical_advance.

(* Refund belongs to the exact terminal prefix that still has its original
   stop. Neither an uncorrelated errno nor a late status is such proof. *)
Definition refund (prefix failed_first terminal unchanged : bool) :=
  prefix && failed_first && terminal && unchanged.
Theorem refund_requires_witness prefix refused terminal stable :
  refund prefix refused terminal stable = true ->
  prefix = true /\ refused = true /\ terminal = true /\ stable = true.
Proof. unfold refund. rewrite !andb_true_iff. tauto. Qed.
Print Assumptions refund_requires_witness.

(* The cold owner pays for the marker before sampling the foreground
   balance. A failed preflight never consumes durable receipt numbers. *)
Definition assign (first count ceiling : nat) (posted : bool) :=
  if posted && (first + count <=? S ceiling) then first + count else first.
Theorem refused_is_free first count limit : assign first count limit false = first.
Proof. reflexivity. Qed.
Theorem only_prefunded first count limit posted :
  first <= S limit -> assign first count limit posted <= S limit.
Proof.
  intro h. unfold assign. destruct (posted && _) eqn:E; [|exact h].
  apply andb_true_iff in E. apply Nat.leb_le. exact (proj2 E).
Qed.
Print Assumptions only_prefunded.

(* One already-admitted group pays for a single contiguous, header-last
   prefix. A rejoin must validate every member before withdrawing any. *)
Module PaidGroup.
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.
Record entry := Row { cost : nat; paid : nat; same : bool }.
Definition eligible e := (cost e <=? paid e) && same e.
Definition total (f : entry -> nat) rows := fold_right Nat.add 0 (map f rows).
Definition rejoin (verified : bool) rows := verified && forallb eligible rows.
Theorem ordered_payment rows : forallb eligible rows = true -> total cost rows <= total paid rows.
Proof.
  induction rows as [|r rs IH]; [cbn;auto|].
  unfold total in *. cbn. unfold eligible in *. rewrite !andb_true_iff, Nat.leb_le.
  intros [[C _] H]. specialize (IH H). lia.
Qed.
Theorem no_partial_join verified rows :
  rejoin verified rows = true -> verified = true /\ (forall r, In r rows -> same r = true).
Proof.
  unfold rejoin. rewrite andb_true_iff, forallb_forall.
  intros [V H]. split; auto. intros r I. specialize (H r I).
  unfold eligible in H. now apply andb_true_iff in H as [_ H].
Qed.
Print Assumptions ordered_payment.
Print Assumptions no_partial_join.
End PaidGroup.

(* The provider may see only a fully assembled immutable message. The
   zero stop is outside the writable range of every contiguous frame;
   a short gather cannot turn a partial staging image into a prefix. *)
Module GatherPrefix.
From Stdlib Require Import Arith Bool Lia.
Definition add start cursor count made limit :=
  if (start =? cursor) && (made =? count) && (cursor + count <=? limit)
  then Some (cursor + count) else None.
Theorem only_contiguous_complete start pos n m bound next :
  add start pos n m bound = Some next ->
  start = pos /\ n = m /\ next = start + n /\ next <= bound.
Proof.
  unfold add. destruct (_ && _ && _) eqn:E; try discriminate.
  rewrite !andb_true_iff, !Nat.eqb_eq, Nat.leb_le in E.
  intros H. inversion H. lia.
Qed.
Definition loan pos bound sealed stop checked :=
  (pos =? bound) && sealed && stop && checked.
Theorem no_partial_offer pos bound s t c : loan pos bound s t c = true ->
  pos = bound /\ s = true /\ t = true /\ c = true.
Proof. unfold loan. rewrite !andb_true_iff, Nat.eqb_eq. tauto. Qed.
Print Assumptions only_contiguous_complete.
Print Assumptions no_partial_offer.
End GatherPrefix.

(* Sparse parent: every touched materialized chunk has a physical row;
   an omitted zero must cover a proved hole, not replace allocated bytes.
   No funding path, independent or contiguous, bypasses the file price. *)
Module SparseParent.
From Stdlib Require Import Arith Bool.
Definition emits (zero hole : bool) := negb (zero && hole).
Definition payable cost limit (prefix : bool) :=
  if cost <=? limit then Some prefix else None.
Theorem omission_requires_both z h : emits z h = false -> z = true /\ h = true.
Proof. unfold emits. rewrite negb_false_iff, andb_true_iff. auto. Qed.
Theorem physical_choice_never_discounts n k p v :
  payable n k p = Some v -> n <= k /\ v = p.
Proof. unfold payable. destruct (n <=? k) eqn:E; try discriminate.
  apply Nat.leb_le in E. intros H. inversion H. auto.
Qed.
Print Assumptions omission_requires_both.
Print Assumptions physical_choice_never_discounts.
End SparseParent.

(* Only a completed placement can request a pressure turn. The owner
   needs no quiet timer or empty dirty group: it drains outstanding
   physical turns, rechecks all live holds and pays exactly one attempt.
   Failure to buy runway creates no credit and never retries this turn. *)
Module RunwayPressure.
Inductive state := Off | Open | Requested.
Definition low s := match s with Open => Requested | other => other end.
Definition admit s := match s with Requested => false | _ => true end.
Definition take s (posted : nat) :=
  match s, posted with Requested, 0 => (Open, true) | _, _ => (s, false) end.
Theorem coalesce s : low (low s) = low s.
Proof. destruct s; reflexivity. Qed.
Theorem cannot_overtake : admit (low Open) = false.
Proof. reflexivity. Qed.
Theorem drain s n : take s (S n) = (s, false).
Proof. destruct s; reflexivity. Qed.
Theorem one_attempt s n s' : take s n = (s', true) ->
  s = Requested /\ n = 0 /\ forall m, take s' m = (Open, false).
Proof. destruct s, n; cbn; intros H; inversion H; repeat split; reflexivity. Qed.
Theorem shutdown_no_maintenance n : take (low Off) n = (Off, false) /\ admit Off = true.
Proof. split; reflexivity. Qed.
Print Assumptions drain.
Print Assumptions one_attempt.
Print Assumptions shutdown_no_maintenance.
End RunwayPressure.

(* The wake is an edge, not the source of the low-water condition.
   Reprice even on a busy mount, independent of successful completions.
   Pins can defer the fold but cannot permanently stall publication. *)
Module RunwayRetry.
Inductive notice := Disabled | Listening | Urgent | Deferred.
Inductive quote := Current | Impossible | Pinned | Funded.
Definition release n := match n with Urgent => Deferred | _ => n end.
Definition dispatch n q :=
  match n, q with
  | Disabled, _ => (Disabled, false)
  | _, Funded => (Listening, true)
  | _, Pinned => (Deferred, false)
  | _, _ => (Listening, false)
  end.
Theorem unpin : dispatch (fst (dispatch Urgent Pinned)) Funded = (Listening, true).
Proof. reflexivity. Qed.
Theorem independent_of_install : dispatch Listening Funded = (Listening, true).
Proof. reflexivity. Qed.
Theorem cannot_hold_forever n : release n <> Urgent.
Proof. destruct n; discriminate. Qed.
Theorem needs_quote n q : snd (dispatch n q) = true -> q = Funded /\ n <> Disabled.
Proof. destruct n, q; try discriminate; split; congruence. Qed.
Print Assumptions unpin.
Print Assumptions independent_of_install.
Print Assumptions cannot_hold_forever.
Print Assumptions needs_quote.
End RunwayRetry.

Module Refilling.
(* A retaining fold does not select a filesystem or convert a claim. Its
   successor append budget excludes the entire live promise at capture.
   While the member worker owns the transition, no new claims, inserts,
   removals or other publishers may race the old physical inventory. *)
Inductive state := Ready | Frozen (root paid : nat) | Reopen.
Definition edits s := match s with Ready => true | _ => false end.
Definition settle s (root held capacity : nat) (both original : bool) :=
  match s with
  | Frozen expected paid =>
    if both && original && (expected =? root) && (held <=? paid) && (paid <=? capacity)
    then Ready else Reopen
  | _ => Reopen
  end.
Lemma held_fixed r p : edits (Frozen r p) = false.
Proof. reflexivity. Qed.
Lemma admission_retained r p root held capacity both original :
  settle (Frozen r p) root held capacity both original = Ready ->
  root = r /\ held <= capacity /\ both = true /\ original = true.
Proof.
  unfold settle. destruct (_ && _) eqn:E; try discriminate.
  repeat rewrite andb_true_iff in E. destruct E as [[[[B O] R] H] C].
  apply Nat.eqb_eq in R. apply Nat.leb_le in H. apply Nat.leb_le in C.
  intros _. repeat split; auto; lia.
Qed.
Print Assumptions admission_retained.
Print Assumptions held_fixed.
End Refilling.

Module RetainingGeometry.
(* A successor gap excludes every retained record. To write the descriptor
   before selection, intersect it with the complement of the old replay and
   selector metadata. All inputs are in aligned sector units. *)
Definition contains (lo hi x y : nat) := lo <= x /\ x < y /\ y <= hi.
Theorem common_gap a b c d x y :
  contains (Nat.max a c) (Nat.min b d) x y <-> contains a b x y /\ contains c d x y.
Proof. unfold contains. lia. Qed.
Inductive Work := Fresh | NoFit | Changed | Selected (stop birth : nat).
Definition rejoin (w : Work) (same : bool) (old : nat*nat) :=
  if same then match w with
  | NoFit => Some old
  | Selected stop birth => Some (stop,birth)
  | _ => None end else None.
Theorem no_speculative_space w same old next : rejoin w same old = Some next ->
  old <> next -> same = true /\ w = Selected (fst next) (snd next).
Proof. destruct same; try discriminate. destruct w; simpl; try discriminate;
  intros H D; inversion H; subst; simpl; intuition congruence. Qed.
Theorem refusal_unchanged old : rejoin NoFit true old = Some old.
Proof. reflexivity. Qed.
Print Assumptions common_gap.
Print Assumptions no_speculative_space.
Print Assumptions refusal_unchanged.
End RetainingGeometry.

Module PhysicalOwner.
(* A published raw member may temporarily exclude direct appends without
   losing receipt authority. Other writers cannot discharge that duty. *)
Inductive duty := Append | Retain | Repack | Repair.
Definition same (a b : duty) : {a=b} + {a<>b}.
Proof. decide equality. Defined.
Inductive gate := Free | Held (holder : duty) | Fenced.
Definition direct g := match g with Free | Held Append => true | _ => false end.
Definition release g who := match g with
  | Held d => if same d who then Free else Fenced
  | _ => Fenced end.
Lemma retaining_no_direct : direct (Held Retain) = false.
Proof. reflexivity. Qed.
Lemma no_wrong_release g who : release g who = Free -> g = Held who.
Proof. destruct g as [|d|]; simpl; try discriminate. destruct (same d who); congruence. Qed.
Print Assumptions retaining_no_direct.
Print Assumptions no_wrong_release.
End PhysicalOwner.
