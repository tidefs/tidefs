(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia.
Import ListNotations.

(* One rule AST, not separate hand-maintained reference and Rust decisions. *)
Record input := I { old : nat; wanted : nat; chunk : nat;
                    tail : option (nat * nat) (* byte start, length *) }.
Inductive expr := Old | Wanted | Chunk | Start | Len
                | Sub (a b : expr) | Min (a b : expr).
Inductive cond := Mapped | Eq (a b : expr) | Lt (a b : expr).
Inductive action := Keep | Refuse | Reuse | Extend (new_len : nat).
Inductive tree := Same | Reject | UseMap | Pad (n : expr)
                | If (c : cond) (yes no : tree).
Definition bounds e := match tail e with None => (0,0) | Some p => p end.
Fixpoint value e x := match x with
 | Old => old e | Wanted => wanted e | Chunk => chunk e
 | Start => fst (bounds e) | Len => snd (bounds e)
 | Sub a b => value e a - value e b | Min a b => Nat.min (value e a) (value e b) end.
Definition guard e c := match c with
 | Mapped => match tail e with None => false | Some _ => true end
 | Eq a b => Nat.eqb (value e a) (value e b)
 | Lt a b => Nat.ltb (value e a) (value e b) end.
Fixpoint run e t := match t with
 | Same => Keep | Reject => Refuse | UseMap => Reuse | Pad n => Extend (value e n)
 | If c a b => if guard e c then run e a else run e b end.
Definition room := Sub Wanted Start.
Definition width := Min Chunk room.
Definition policy := If (Eq Old Wanted) Same
  (If Mapped (If (Lt room Len) Reject (If (Lt Len width) (Pad width) UseMap)) UseMap).

(* The recovered map supplies exact, positive canonical payload lengths. The
   optional summary is absent exactly when the map is empty; otherwise its
   ordinal and length occur in the map and its ordinal dominates every row. *)
Definition entry := (nat * nat)%type. (* chunk ordinal, payload length *)
Definition valid c o (m : list entry) := forall i n, In (i,n) m ->
  0 < n /\ n = Nat.min c (o - i*c).
Definition highest (m : list entry) (h : option entry) := match h with
 | None => m = []
 | Some (j,k) => In (j,k) m /\ forall i n, In (i,n) m -> i <= j end.
Definition input_of c o w (h : option entry) := I o w c
  (option_map (fun p => (fst p*c,snd p)) h).
Definition crosses c w (m : list entry) := exists i n, In (i,n) m /\ w < i*c+n.
Definition step c o w h := run (input_of c o w h) policy.

Lemma valid_end c o m i n : valid c o m -> In (i,n) m -> i*c+n <= o /\ n <= c.
Proof. intros V H; specialize (V _ _ H); lia. Qed.
Lemma earlier_end c i n j : i < j -> n <= c -> i*c+n <= j*c.
Proof. intros. assert (S i*c <= j*c) by (apply Nat.mul_le_mono_r; lia).
  simpl in *. lia. Qed.
Lemma dominant_end c o m j k : valid c o m -> highest m (Some (j,k)) ->
  forall i n, In (i,n) m -> i*c+n <= j*c+k.
Proof. intros V [Hj Hi] i n H. specialize (Hi _ _ H).
  destruct (Nat.eq_dec i j) as [->|N].
  - specialize (V j); pose proof (V _ H); pose proof (V _ Hj); lia.
  - pose proof (valid_end _ _ _ _ _ V H) as [_ B]; pose proof (earlier_end c i n j ltac:(lia) B); lia.
Qed.

Theorem refuse_exactly_protected c o w m h : valid c o m -> highest m h ->
  (step c o w h = Refuse <-> crosses c w m).
Proof. intros V H. destruct h as [[j k]|].
  - pose proof (dominant_end _ _ _ _ _ V H) as D. destruct H as [J _].
    pose proof (V _ _ J) as [K _]. unfold step, policy,room,width,input_of; simpl.
    destruct (o =? w) eqn:E.
    + apply Nat.eqb_eq in E; subst. split; [discriminate|]. intros (i&n&H&X).
      pose proof (valid_end _ _ _ _ _ V H); lia.
    + destruct (w - j*c <? k) eqn:B.
      * apply Nat.ltb_lt in B; split; [intros _; exists j,k; split; [assumption|lia]|auto].
      * apply Nat.ltb_ge in B. destruct (k <? Nat.min c (w-j*c)); split; try discriminate;
          intros (i&n&H&X); specialize (D _ _ H); lia.
  - cbn [highest] in H. subst m. simpl. unfold step,policy,input_of; simpl. destruct (o =? w); split;
      try discriminate; intros (i&n&H&_); inversion H.
Qed.

Definition applied a (h : option entry) i n := match a,h with
 | Extend k, Some (j,_) => if Nat.eqb i j then k else n
 | _,_ => n end.
Theorem accepted_geometry c o w m h : valid c o m -> highest m h ->
  step c o w h <> Refuse -> forall i n, In (i,n) m ->
  applied (step c o w h) h i n = Nat.min c (w-i*c) /\ n <= Nat.min c (w-i*c).
Proof. intros V H OK i n InM. destruct h as [[j k]|]; [|cbn [highest] in H; subst m; inversion InM].
  pose proof (V _ _ InM) as [N NW]. pose proof (proj1 H) as J.
  pose proof (V _ _ J) as [K KW]. pose proof (proj2 H _ _ InM) as IJ.
  pose proof (proj2 (refuse_exactly_protected c o w m (Some (j,k)) V H)) as F.
  assert (Safe: j*c+k <= w) by (apply Nat.nlt_ge; intro Bad; apply OK, F; exists j,k; auto).
  unfold step,policy,room,width,input_of in *; simpl in *.
  destruct (o =? w) eqn:E; [apply Nat.eqb_eq in E; subst; simpl; lia|].
  destruct (w-j*c <? k) eqn:B; [apply Nat.ltb_lt in B; lia|].
  destruct (Nat.eq_dec i j) as [->|NE].
  - rewrite NW, <- KW. destruct (k <? Nat.min c (w-j*c)) eqn:L; simpl;
      try rewrite Nat.eqb_refl; try apply Nat.ltb_lt in L; try apply Nat.ltb_ge in L; lia.
  - assert (Earlier:i*c+c<=j*c) by (apply earlier_end;lia).
    pose proof (valid_end _ _ _ _ _ V J).
    destruct (k <? Nat.min c (w-j*c)); simpl; try rewrite (proj2 (Nat.eqb_neq _ _) NE); lia.
Qed.

(* The executor changes only the live map. Indexed immutable payloads model
   already-verified frames; reading an absent chunk yields zero, not an error. *)
Definition payloads := nat -> option (list nat).
Definition represents (m : list entry) (f : payloads) :=
  forall i bs, f i = Some bs -> In (i,length bs) m.
Definition pad_to (k : nat) (bs : list nat) := bs ++ repeat 0 (k-length bs).
Definition result_frames a h (f : payloads) : payloads := fun i =>
  option_map (fun bs => pad_to (applied a h i (length bs)) bs) (f i).
Definition byte_at (f : payloads) i ix :=
  match f i with None => 0 | Some bs => nth ix bs 0 end.
Definition observe c cap (f : payloads) i ix : option nat :=
  if andb (ix <? c) (i*c+ix <? cap) then Some (byte_at f i ix) else None.

Lemma padded_lookup bs k ix : nth ix (pad_to k bs) 0 = nth ix bs 0.
Proof. unfold pad_to. destruct (Nat.lt_ge_cases ix (length bs)).
  - apply app_nth1; assumption.
  - rewrite app_nth2 by assumption. rewrite (nth_overflow bs) by assumption.
    generalize (ix-length bs); generalize (k-length bs). intros n.
    induction n; intros [|j]; simpl; auto.
Qed.
Lemma result_lookup a h f i ix : byte_at (result_frames a h f) i ix = byte_at f i ix.
Proof. unfold byte_at,result_frames; destruct (f i); simpl; auto using padded_lookup. Qed.
Theorem live_prefix c o w h f i ix : ix < c -> i*c+ix < o -> i*c+ix < w ->
  observe c w (result_frames (step c o w h) h f) i ix = observe c o f i ix.
Proof. intros B O W; unfold observe. rewrite (proj2 (Nat.ltb_lt _ _) B),
  (proj2 (Nat.ltb_lt _ _) O),(proj2 (Nat.ltb_lt _ _) W). simpl. now rewrite result_lookup. Qed.
Theorem fresh_bytes_zero c o w m h f i ix : valid c o m -> represents m f ->
  ix < c -> o <= i*c+ix -> i*c+ix < w ->
  observe c w (result_frames (step c o w h) h f) i ix = Some 0.
Proof. intros V R B O W. unfold observe. rewrite (proj2 (Nat.ltb_lt _ _) B),
  (proj2 (Nat.ltb_lt _ _) W). simpl. rewrite result_lookup. unfold byte_at.
  destruct (f i) as [bs|] eqn:H; [|reflexivity].
  pose proof (valid_end _ _ _ _ _ V (R _ _ H)); rewrite nth_overflow by lia; reflexivity. Qed.
Theorem realized_lengths c o w m h f i bs : valid c o m -> highest m h -> represents m f ->
  step c o w h <> Refuse -> f i = Some bs -> exists bs',
  result_frames (step c o w h) h f i = Some bs' /\ length bs' = Nat.min c (w-i*c).
Proof. intros V H R OK B. pose proof (accepted_geometry _ _ _ _ _ V H OK _ _ (R _ _ B)) as [E N].
  unfold result_frames; rewrite B; simpl. eexists; split; [reflexivity|].
  unfold pad_to. rewrite length_app,repeat_length,E. lia. Qed.

Record version := Version { capacity : nat; data : payloads }.
Record pool := Pool { live : version; saved : nat -> option version }.
Definition resize c w h p := let a := step c (capacity (live p)) w h in
  match a with Keep | Refuse => p | _ =>
    Pool (Version w (result_frames a h (data (live p)))) (saved p) end.
Theorem pinned_version_unchanged c w h p id : saved (resize c w h p) id = saved p id.
Proof. unfold resize; destruct (step c (capacity (live p)) w h); reflexivity. Qed.

(* Finite unsigned word lowering. Saturating subtraction and min have no
   overflowing intermediate. The abstract machine clamps each arithmetic
   result at its maximum word, so the lemma applies also at u64::MAX. *)
Definition fits lim e := old e <= lim /\ wanted e <= lim /\ chunk e <= lim /\
  fst (bounds e) <= lim /\ snd (bounds e) <= lim.
Fixpoint word lim e x := match x with
 | Old => old e | Wanted => wanted e | Chunk => chunk e
 | Start => fst (bounds e) | Len => snd (bounds e)
 | Sub a b => Nat.min lim (word lim e a - word lim e b)
 | Min a b => Nat.min (word lim e a) (word lim e b) end.
Lemma lower_expr lim e x : fits lim e -> word lim e x = value e x /\ value e x <= lim.
Proof. unfold fits; intros. induction x; simpl in *; lia. Qed.
Definition word_guard lim e c := match c with
 | Mapped => match tail e with None => false | Some _ => true end
 | Eq a b => Nat.eqb (word lim e a) (word lim e b)
 | Lt a b => Nat.ltb (word lim e a) (word lim e b) end.
Fixpoint word_run lim e t := match t with
 | Same => Keep | Reject => Refuse | UseMap => Reuse | Pad n => Extend (word lim e n)
 | If c a b => if word_guard lim e c then word_run lim e a else word_run lim e b end.
Theorem word_refines_rule lim e t : fits lim e -> word_run lim e t = run e t.
Proof. intro F. induction t; simpl; try reflexivity.
  - now rewrite (proj1 (lower_expr _ _ _ F)).
  - rewrite IHt1,IHt2. assert (word_guard lim e c = guard e c) as ->; [|reflexivity].
    destruct c; simpl; try reflexivity; now repeat rewrite (proj1 (lower_expr _ _ _ F)). Qed.

Lemma keep_exactly_same c o w h : step c o w h = Keep <-> o = w.
Proof. unfold step,policy,input_of; simpl. destruct (o =? w) eqn:E.
  - apply Nat.eqb_eq in E; tauto.
  - apply Nat.eqb_neq in E. destruct h as [[j k]|]; simpl.
    + destruct (w-j*c <? k), (k <? Nat.min c (w-j*c)); split; congruence.
    + split; congruence.
Qed.
Theorem refused_is_identity c w h p : step c (capacity (live p)) w h = Refuse ->
  resize c w h p = p.
Proof. unfold resize; intros ->; reflexivity. Qed.
Theorem published_capacity c w h p : step c (capacity (live p)) w h <> Refuse ->
  capacity (live (resize c w h p)) = w.
Proof. unfold resize. destruct (step c (capacity (live p)) w h) eqn:A; simpl; try congruence.
  intros _. now apply keep_exactly_same in A. Qed.
Theorem published_read c w m h p i ix :
  valid c (capacity (live p)) m -> highest m h -> represents m (data (live p)) ->
  step c (capacity (live p)) w h <> Refuse -> ix < c -> i*c+ix < w ->
  let after := live (resize c w h p) in
  observe c (capacity after) (data after) i ix =
  if i*c+ix <? capacity (live p) then observe c (capacity (live p)) (data (live p)) i ix
  else Some 0.
Proof. intros V H R OK B W. cbn zeta. rewrite (published_capacity _ _ _ _ OK).
  pose proof (live_prefix c (capacity (live p)) w h (data (live p)) i ix B) as Prefix.
  pose proof (fresh_bytes_zero c (capacity (live p)) w m h (data (live p)) i ix V R B) as Zero.
  unfold resize. destruct (step c (capacity (live p)) w h) eqn:A; [|contradiction| |]; simpl.
  - apply keep_exactly_same in A. rewrite A. rewrite (proj2 (Nat.ltb_lt _ _) W). reflexivity.
  - destruct (i*c+ix <? capacity (live p)) eqn:L;
    [apply Nat.ltb_lt in L; apply Prefix|apply Nat.ltb_ge in L; apply Zero]; assumption.
  - destruct (i*c+ix <? capacity (live p)) eqn:L;
    [apply Nat.ltb_lt in L; apply Prefix|apply Nat.ltb_ge in L; apply Zero]; assumption.
Qed.

(* The adapter takes the greatest verified ordinal and its payload length.
   Even the byte start fits the machine word: no unchecked product is needed. *)
Theorem recovered_input_fits lim c o w m h : c <= lim -> o <= lim -> w <= lim ->
  valid c o m -> highest m h -> fits lim (input_of c o w h).
Proof. intros C O W V H. destruct h as [[j k]|]; unfold fits,input_of,bounds; simpl.
  - pose proof (valid_end _ _ _ _ _ V (proj1 H)); lia.
  - lia.
Qed.
