(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool Lia.
Require Import FileKey.
Import ListNotations.
Local Open Scope N_scope.

(* On input Rust has checked the stride and split these byte fields. The
   first field contains the offset, allocation generation and revision. *)
Record row := Row { address : list N; extent : list N; tag : list N; digest : list N }.
Definition zeros n := repeat 0 n.
Definition blank bs n := if list_eq_dec N.eq_dec bs (zeros n) then true else false.
Lemma blank_exact bs n : blank bs n = true <-> bs = zeros n.
Proof. unfold blank; destruct (list_eq_dec _ _ _); intuition congruence. Qed.
Inductive branch := ReadHole | VerifyReference | InvalidRow.
Definition route_with {P R} (both : P -> P -> P) (choose : P -> R -> R -> R)
  (hole refer bad : R) (kind addr hash : P) := choose kind (choose (both addr hash) hole bad) refer.
Definition route := route_with andb (fun b x y => if b then x else y) ReadHole VerifyReference InvalidRow.
Definition classify r := route (blank (tag r) 4) (blank (address r) 24) (blank (digest r) 32).
Theorem hole_fields_exact r : classify r = ReadHole <->
  tag r = zeros 4 /\ address r = zeros 24 /\ digest r = zeros 32.
Proof.
  unfold classify,route,route_with. rewrite <- !blank_exact.
  destruct (blank (tag r) 4), (blank (address r) 24), (blank (digest r) 32); cbn; intuition congruence.
Qed.
Theorem reference_only r : classify r = VerifyReference <-> tag r <> zeros 4.
Proof.
  unfold classify,route,route_with; rewrite <- blank_exact. destruct (blank (tag r) 4),
    (blank (address r) 24 && blank (digest r) 32); intuition congruence.
Qed.
Definition hole_row n := Row (zeros 24) (little 4 n) (zeros 4) (zeros 32).
Definition bytes r := address r ++ extent r ++ tag r ++ digest r.
Lemma hole_stride n : length (bytes (hole_row n)) = 64%nat.
Proof. unfold bytes,hole_row; cbn [address extent tag digest]; rewrite !length_app,little_width; reflexivity. Qed.
(* Reverse direction too: no other four bytes can spell the same u32. *)
Lemma little_inverse bs : Forall (fun b => b < 256) bs -> little (length bs) (number bs) = bs.
Proof. intro H; induction H as [|b rest Small Rest IH]; [reflexivity|]. cbn [little length number].
  replace (256 * number rest) with (number rest * 256) by lia.
  rewrite N.Div0.mod_add, N.div_add by discriminate. rewrite N.mod_small,N.div_small by exact Small.
  cbn [N.add]. rewrite IH; reflexivity. Qed.
Definition span_with {P} (both either : P -> P -> P) (positive bounded last full : P) :=
  both (both positive bounded) (either last full).
Definition length_ok (limit n : N) (interior : bool) :=
  span_with andb orb (0 <? n) (n <=? limit) (negb interior) (n =? limit).
Theorem span_exact limit n interior : length_ok limit n interior = true <->
  0 < n <= limit /\ (interior = true -> n = limit).
Proof. unfold length_ok,span_with; rewrite !andb_true_iff, orb_true_iff,N.ltb_lt,N.leb_le,N.eqb_eq;
  destruct interior; cbn; intuition congruence. Qed.
Definition decode_hole limit interior r := match classify r with ReadHole =>
  let n := number (extent r) in if length_ok limit n interior then Some n else None | _ => None end.
Theorem unique_hole limit interior r n : length (extent r) = 4%nat -> Forall (fun b => b < 256) (extent r) ->
  decode_hole limit interior r = Some n -> r = hole_row n /\ length_ok limit n interior = true.
Proof.
  intros W B. unfold decode_hole. destruct (classify r) eqn:C; try discriminate.
  destruct (length_ok limit (number (extent r)) interior) eqn:L; [|discriminate].
  intros E; injection E as E; subst n. split; [|exact L].
  apply hole_fields_exact in C as [T [A D]]. pose proof (little_inverse _ B) as I; rewrite W in I.
  destruct r; unfold hole_row; cbn in *; congruence.
Qed.
Theorem hole_round_trip limit interior n : n < capacity 4 -> length_ok limit n interior = true ->
  decode_hole limit interior (hole_row n) = Some n.
Proof. intros Bound Good. assert (C : classify (hole_row n) = ReadHole) by (apply hole_fields_exact; repeat split).
  unfold decode_hole; rewrite C; cbn [hole_row extent]; rewrite little_round_trip,Good by exact Bound; reflexivity. Qed.
