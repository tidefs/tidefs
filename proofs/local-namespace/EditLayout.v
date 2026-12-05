(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require Import FileLength SparseRow.
Import ListNotations.

(* Count from the final byte rather than rounding n+page-1: this also
   reserves one zero-width direct data frame for the empty file. *)
Definition count_with {T} (pred:T->T) (divide:T->T->T) (succ:T->T) n page := succ (divide (pred n) page).
Definition chunks_for := count_with Nat.pred Nat.div S.
Definition width_with {T} (sub meet:T->T->T) n base page := meet (sub n base) page.
Definition width_at page n i := width_with Nat.sub Nat.min n (i*page) page.
Definition widths page n := map (width_at page n) (seq 0 (chunks_for n page)).
Definition indirect_with {P} (both either:P->P->P) nonempty multiple hole := both nonempty (either multiple hole).
Definition is_map page n hole := indirect_with andb orb (0 <? n) (1 <? chunks_for n page) hole.
Lemma count_boundary page n : 0 < page -> let k := Nat.pred n / page in
  (n=0 /\ k=0) \/ (k*page < n <= (S k)*page).
Proof. intro P; destruct n as [|n]; cbn [Nat.pred]; [left; split; [auto|apply Nat.div_small; lia]|right].
  pose proof (Nat.div_mod n page ltac:(lia)); pose proof (Nat.mod_upper_bound n page ltac:(lia)); nia. Qed.
Theorem planner_bounds page n slots i : 0<page -> 0<slots -> n<=slots*page -> i<chunks_for n page ->
  chunks_for n page <= slots /\ i*page <= n.
Proof. intros P Slt Bound I; pose proof (count_boundary page n P) as H; cbv zeta in H.
  unfold chunks_for,count_with in *; destruct H as [[Z K]|H]; nia. Qed.
Lemma map_constant_on {A B} (f:A->B) a xs : (forall i, In i xs -> f i = a) -> map f xs = repeat a (length xs).
Proof. induction xs as [|x xs IH]; cbn; intros H; auto. rewrite H, IH; [reflexivity|intros; apply H; auto|auto]. Qed.
Theorem planned_widths page n : 0<page -> let k := Nat.pred n / page in let tail := n-k*page in
  widths page n = repeat page k ++ [tail] /\ n=k*page+tail /\ tail<=page /\ (0<n -> 0<tail).
Proof.
  intros P; cbv zeta. set (k := Nat.pred n / page). pose proof (count_boundary page n P) as B; fold k in B.
  assert (W : k*page <= n /\ n-k*page <= page /\ (0<n -> 0<n-k*page)) by (destruct B as [[Z K]|B]; nia).
  split; [|lia]. unfold widths,chunks_for,count_with. fold k. rewrite seq_S,map_app. cbn [Nat.add map].
  assert (Pre : map (width_at page n) (seq 0 k) = repeat page k).
  { rewrite (map_constant_on _ page),length_seq; [reflexivity|]. intros i I; apply in_seq in I.
    unfold width_at,width_with; apply Nat.min_r; nia. }
  rewrite Pre. unfold width_at,width_with. rewrite Nat.min_l by lia. reflexivity.
Qed.
Lemma full_tail_admitted page k t : 0<t<=page -> admitted page (repeat page k ++ [t]).
Proof.
  intros Bound. induction k as [|k IH].
  - split; [discriminate|]. cbn [repeat app accepted_rows]. apply andb_true_iff; split; [apply span_exact; cbn [interior]; intuition (try discriminate; lia)|reflexivity].
  - destruct IH as [Non A]. split; [discriminate|]. cbn [repeat app accepted_rows]. apply andb_true_iff; split; [apply span_exact; intuition lia|exact A].
Qed.
Definition recoverable page slots hole indirect ws :=
  if indirect : bool then admitted page ws /\ length ws<=slots /\ (1<length ws \/ hole=true)
  else exists w, ws=[w] /\ w<=page /\ (w=0 \/ hole=false).
Definition recovered_length page indirect ws := if indirect : bool then reported page ws else hd 0 ws.
Theorem staged_layout_recovers page slots n hole : 0<page -> 0<slots -> n<=slots*page ->
  let ws := widths page n in let ind := is_map page n hole in
  recoverable page slots hole ind ws /\ recovered_length page ind ws = n.
Proof.
  intros P Slots Bound. pose proof (planned_widths page n P) as [W [Total [Cap Pos]]].
  pose proof (planner_bounds page n slots 0 P Slots Bound ltac:(unfold chunks_for,count_with; lia)) as [Fit _].
  set (k := Nat.pred n / page) in *. unfold chunks_for,count_with in Fit; fold k in Fit.
  cbv zeta. rewrite W. unfold is_map,indirect_with,chunks_for,count_with; fold k.
  destruct (0 <? n) eqn:N.
  - apply Nat.ltb_lt in N. assert (A : admitted page (repeat page k ++ [n-k*page])) by (apply full_tail_admitted; lia).
    destruct (canonical_size page k (n-k*page)) as [L [End Sum]].
    destruct (Nat.ltb_spec 1 (S k)) as [Many|One], hole; cbn [andb orb recoverable recovered_length].
    all: try solve [rewrite reported_exact by exact A; rewrite L,Sum; intuition lia].
    assert (K:k=0) by lia. rewrite K. cbn. split; [exists n; split; [now rewrite Nat.sub_0_r|]; split; [lia|auto]|lia].
  - apply Nat.ltb_ge in N. assert (Z:n=0) by lia. assert (K:k=0) by (unfold k; rewrite Z; apply Nat.div_small; lia).
    rewrite K,Z. cbn. split; [exists 0; auto with arith|reflexivity].
Qed.
Corollary one_slot_kind page n hole : 0<page -> n<=page ->
  chunks_for n page=1 /\ is_map page n hole = ((0 <? n) && hole)%bool.
Proof. intros P Fits. assert (Div:Nat.pred n / page=0) by (apply Nat.div_small; lia).
  unfold is_map,indirect_with,chunks_for,count_with. rewrite Div; reflexivity || auto. Qed.
