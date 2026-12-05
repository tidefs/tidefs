(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Lia.
Import ListNotations.

(* A byte is marked absent only when verifying its containing frame fails.
   The independent specification slices the logical file before collecting
   results: a failure outside the requested range must not spoil the read. *)
Definition slice {A} off count (xs : list A) := firstn count (skipn off xs).
Definition step_with {T} (sub meet : T -> T -> T) (off count width : T) :=
  let take := meet count (sub width off) in (take, sub off width, sub count take).
Definition step := step_with Nat.sub Nat.min.
Lemma firstn_cap {A} n (xs : list A) : firstn (Nat.min n (length xs)) xs = firstn n xs.
Proof. destruct (Nat.le_ge_cases n (length xs)); [rewrite Nat.min_l by lia|rewrite Nat.min_r, !firstn_all2 by lia]; auto. Qed.
Lemma read_step_bounds off count w : let '(n,_,leftover) := step off count w in
  n + leftover = count /\ (n > 0 -> off + n <= w).
Proof. unfold step,step_with; lia. Qed.
Lemma clip_slice {A} off count (xs : list A) : slice off (Nat.min count (length xs - off)) xs = slice off count xs.
Proof. unfold slice; rewrite <- length_skipn; apply firstn_cap. Qed.
Lemma slice_split {A} off count (xs ys : list A) :
  let '(take,next,leftover) := step off count (length xs) in
  slice off count (xs ++ ys) = slice off take xs ++ slice next leftover ys.
Proof. unfold slice,step,step_with. rewrite skipn_app, firstn_app, length_skipn.
  replace (count - Nat.min count (length xs - off)) with (count - (length xs - off)) by lia.
  rewrite <- length_skipn, firstn_cap; reflexivity. Qed.
Lemma slice_repeat {A} off count (x:A) width : slice off count (repeat x width) = repeat x (Nat.min count (width-off)).
Proof.
  assert (S : forall o w, skipn o (repeat x w) = repeat x (w-o)).
  { induction o; intros [|w]; cbn; auto. }
  unfold slice; rewrite S. generalize (width-off) as rem. revert count; induction count; intros [|rem]; cbn; auto.
  f_equal; apply IHcount.
Qed.
Section Read.
Context {Byte : Type} (zero : Byte).
Inductive chunk := Hole (n:nat) | Frame (verified:bool) (payload:list Byte).
Definition width c := match c with Hole n => n | Frame _ bs => length bs end.
Definition observed c := match c with Hole n => repeat (Some zero) n
  | Frame true bs => map (@Some Byte) bs | Frame false bs => repeat None (length bs) end.
Lemma observed_width c : length (observed c) = width c.
Proof. destruct c as [n|[] bs]; cbn; rewrite ?length_map, ?repeat_length; auto. Qed.
Definition join (a b : option (list Byte)) := match a,b with Some xs,Some ys => Some (xs++ys) | _,_ => None end.
Fixpoint collect (xs : list (option Byte)) : option (list Byte) := match xs with [] => Some []
  | None::_ => None | Some b::ys => option_map (cons b) (collect ys) end.
Lemma collect_app xs ys : collect (xs ++ ys) = join (collect xs) (collect ys).
Proof. induction xs as [|[b|] xs IH]; cbn; [destruct (collect ys)|rewrite IH; destruct (collect xs), (collect ys)|]; reflexivity. Qed.
Lemma collect_map xs : collect (map (@Some Byte) xs) = Some xs.
Proof. induction xs as [|x xs IH]; cbn; [reflexivity|rewrite IH; reflexivity]. Qed.
Lemma collect_zeros n : collect (repeat (Some zero) n) = Some (repeat zero n).
Proof. induction n as [|n IH]; cbn; [reflexivity|rewrite IH; reflexivity]. Qed.
Inductive action := Skip | Zeros | Verify.
Definition dispatch (empty hole : bool) := if empty then Skip else if hole then Zeros else Verify.
Definition piece c off n : option (list Byte) := match dispatch (n =? 0) (match c with Hole _ => true | _ => false end) with
  | Skip => Some [] | Zeros => Some (repeat zero n) | Verify =>
    match c with Frame true bs => Some (slice off n bs) | _ => None end end.
Lemma piece_exact c off count : let n := Nat.min count (width c - off) in
  piece c off n = collect (slice off n (observed c)).
Proof.
  destruct c as [w|[] bs]; cbn [width observed]; cbv zeta; unfold piece;
  destruct (Nat.min count (_ - off)) as [|n] eqn:E; cbn [dispatch Nat.eqb]; try reflexivity.
  - rewrite slice_repeat. replace (Nat.min (S n) (w-off)) with (S n) by lia. rewrite collect_zeros; reflexivity.
  - unfold slice; rewrite skipn_map,firstn_map,collect_map; reflexivity.
  - rewrite slice_repeat. replace (Nat.min (S n) (length bs-off)) with (S n) by lia; reflexivity.
Qed.
Fixpoint scan chunks off count := match chunks with [] => Some [] | c::cs =>
  let '(n,next,leftover) := step off count (width c) in join (piece c off n) (scan cs next leftover) end.
Theorem sparse_read_exact chunks off count : scan chunks off count =
  collect (slice off count (flat_map observed chunks)).
Proof.
  revert off count. induction chunks as [|c cs IH]; intros off count; cbn [flat_map scan].
  - unfold slice; rewrite skipn_nil,firstn_nil; reflexivity.
  - rewrite slice_split. unfold step,step_with. rewrite observed_width,collect_app,IH,piece_exact. reflexivity.
Qed.
Lemma collect_fault xs : collect xs = None <-> In None xs.
Proof. induction xs as [|[b|] xs IH]; cbn; [intuition discriminate|destruct (collect xs); cbn in *; intuition congruence|tauto]. Qed.
Corollary sparse_fault_exact chunks off count : scan chunks off count = None <->
  In None (slice off count (flat_map observed chunks)).
Proof. rewrite sparse_read_exact; apply collect_fault. Qed.
End Read.
