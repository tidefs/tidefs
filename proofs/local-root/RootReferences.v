(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.Byte Bool.Bool NArith List PeanoNat Lia.
Require Import RootHeader.
Import ListNotations.
Local Open Scope N_scope.

Record row := Ref { addr : N; revision : N; payload : N; digest : octets }.
Inductive col := Address | Allocation | Revision | Payload | Tag | Digest.
Definition cols := [Address;Allocation;Revision;Payload;Tag;Digest].
Definition size c : nat := match c with Address|Allocation|Revision=>8 | Payload|Tag=>4 | Digest=>32 end.
Definition cell r c := match c with Address=>encode_le 8 (addr r) | Allocation=>encode_le 8 1
  | Revision=>encode_le 8 (revision r) | Payload=>encode_le 4 (payload r)
  | Tag=>[x02;x00;x00;x00] | Digest=>digest r end.
Definition row_wire r := flat_map (cell r) cols.
Definition typed r := addr r < capacity 8 /\ revision r < capacity 8 /\ payload r < capacity 4 /\ length (digest r) = 32%nat.
Lemma cell_width r f : typed r -> length (cell r f) = size f.
Proof. destruct f; intros [_ [_ [_ D]]]; cbn [cell size]; now rewrite ?le_width. Qed.
Lemma row_width r : typed r -> length (row_wire r) = 64%nat.
Proof. intro T; unfold row_wire,cols; cbn [flat_map]; rewrite !app_length,!cell_width by exact T; reflexivity. Qed.
Definition assign (r : row) f b := match f with
| Address=>Ref (decode_le b) (revision r) (payload r) (digest r)
| Revision=>Ref (addr r) (decode_le b) (payload r) (digest r)
| Payload=>Ref (addr r) (revision r) (decode_le b) (digest r)
| Digest=>Ref (addr r) (revision r) (payload r) b
| _ => r end.
Fixpoint scan fs xs r := match fs with nil => r | f::tl =>
  scan tl (skipn (size f) xs) (assign r f (firstn (size f) xs)) end.
Definition raw xs := scan cols xs (Ref 0 0 0 []).
Lemma scan_wire fs r acc rest : typed r -> scan fs (flat_map (cell r) fs ++ rest) acc =
  fold_left (fun a f => assign a f (cell r f)) fs acc.
Proof. intro T; revert acc; induction fs as [|f tl IH]; intro acc; [reflexivity|].
  cbn [scan flat_map fold_left]; rewrite <-app_assoc, <- (cell_width r f T), skip_segment,first_segment; apply IH. Qed.
Lemma raw_roundtrip r rest : typed r -> raw (row_wire r ++ rest) = r.
Proof. intro T. unfold raw,row_wire; rewrite scan_wire by exact T; destruct T as [A [R [P D]]];
  unfold cols; cbn [fold_left assign cell addr revision payload digest]; rewrite !le_roundtrip by assumption; destruct r; reflexivity. Qed.

(* Numeric admission is separate from authentication and canonical encoding.
   high is the aligned start of the backup label area; no u64 addition in
   the executable guard, hence no wrap if presented an enormous address. *)
Inductive check := Aligned | AboveLabel | BelowBackup | LiveRevision | NoFuture | PayloadFits.
Definition checks := [Aligned;AboveLabel;BelowBackup;LiveRevision;NoFuture;PayloadFits].
Definition holds high gen r c := match c with Aligned=> addr r mod 4096 =? 0 | AboveLabel=>1048576 <=? addr r
| BelowBackup=>addr r <? high | LiveRevision=>0 <? revision r | NoFuture=>revision r <=? gen | PayloadFits=>payload r <=? 4032 end.
Definition allowed hi g r := forallb (holds hi g r) checks.
Definition admissible hi g r := addr r mod 4096 = 0 /\ 1048576 <= addr r < hi /\ 0 < revision r <= g /\ payload r <= 4032.
Lemma allowed_exact hi g r : allowed hi g r = true <-> admissible hi g r.
Proof. unfold allowed,checks,admissible; cbn [forallb holds]; rewrite !andb_true_iff,!N.eqb_eq,!N.leb_le,!N.ltb_lt; tauto. Qed.
Lemma whole_frame hi g r : hi mod 4096 = 0 -> admissible hi g r -> addr r + 4096 <= hi.
Proof. intros H [A [[_ B] _]]. pose proof (N.div_mod hi 4096 ltac:(discriminate)) as X.
  pose proof (N.div_mod (addr r) 4096 ltac:(discriminate)) as Y. rewrite H in X; rewrite A in Y; lia. Qed.

Record roots := Refs { catalog : row; allocator : row; lifecycle : row }.
Definition all3 (f : row -> bool) rs := f (catalog rs) && f (allocator rs) && f (lifecycle rs).
Definition separate rs := let a:=addr (catalog rs) in let b:=addr (allocator rs) in let c:=addr (lifecycle rs) in
  negb (a =? b) && negb (a =? c) && negb (b =? c).
Definition good hi g rs := admissible hi g (catalog rs) /\ admissible hi g (allocator rs) /\ admissible hi g (lifecycle rs) /\
  addr (catalog rs) <> addr (allocator rs) /\ addr (catalog rs) <> addr (lifecycle rs) /\ addr (allocator rs) <> addr (lifecycle rs).
Lemma good_exact hi g rs : all3 (allowed hi g) rs && separate rs = true <-> good hi g rs.
Proof. unfold all3,separate,good. rewrite !andb_true_iff,!negb_true_iff,!N.eqb_neq,!allowed_exact; tauto. Qed.
Definition padding := (4096 - 32 - 136 - 3 * 64)%nat.
Definition wire rs := row_wire (catalog rs) ++ row_wire (allocator rs) ++ row_wire (lifecycle rs) ++ repeat x00 padding.
Definition fields xs := Refs (raw xs) (raw (skipn 64 xs)) (raw (skipn 128 xs)).
Definition typed3 rs := typed (catalog rs) /\ typed (allocator rs) /\ typed (lifecycle rs).
Lemma fields_wire rs : typed3 rs -> fields (wire rs) = rs.
Proof.
  destruct rs as [a b c]; intros [A [B C]]. unfold fields,wire; cbn [catalog allocator lifecycle] in *.
  assert (W : skipn 64 (row_wire a ++ row_wire b ++ row_wire c ++ repeat x00 padding) = row_wire b ++ row_wire c ++ repeat x00 padding).
  { rewrite <- (row_width a A) at 1; apply skip_segment. }
  rewrite W. rewrite (app_assoc (row_wire a) (row_wire b) _).
  assert (L : length (row_wire a ++ row_wire b) = 128%nat) by (rewrite app_length, (row_width _ A), (row_width _ B); reflexivity).
  rewrite <- L at 1. rewrite skip_segment, <- app_assoc, !raw_roundtrip by assumption. reflexivity.
Qed.
Definition parse_body hi g xs := let rs := fields xs in
  if (all3 (allowed hi g) rs && separate rs) && equal_bytes xs (wire rs) then Some rs else None.
Theorem parse_body_exact hi g xs rs : typed3 rs ->
  (parse_body hi g xs = Some rs <-> good hi g rs /\ xs = wire rs).
Proof. intro T; unfold parse_body; split.
  - destruct (_ && _) eqn:E; try discriminate. intros [= <-]. apply andb_true_iff in E as [G W];
    split; [now apply good_exact|now apply equal_bytes_spec].
  - intros [G ->]; rewrite fields_wire by exact T. apply good_exact in G; rewrite G.
    assert (E : equal_bytes (wire rs) (wire rs) = true) by (apply equal_bytes_spec; reflexivity); now rewrite E.
Qed.

Lemma raw_typed xs : (64 <= length xs)%nat -> typed (raw xs).
Proof. intro H. unfold raw,cols,typed; cbn [scan assign size addr revision payload digest].
  repeat split; try (eapply N.lt_le_trans; [apply le_bounded|]);
    rewrite ?firstn_length, ?skipn_length;
    repeat match goal with |- context[Nat.min ?n ?m] => rewrite (Nat.min_l n m) by lia end;
    reflexivity.
Qed.
Lemma parsed_typed xs : (192 <= length xs)%nat -> typed3 (fields xs).
Proof. intro L; unfold fields,typed3; cbn [catalog allocator lifecycle]; split; [|split];
  apply raw_typed; rewrite ?skipn_length; lia. Qed.
Theorem body_sound hi g xs rs : (192 <= length xs)%nat -> parse_body hi g xs = Some rs ->
  typed3 rs /\ good hi g rs /\ xs = wire rs.
Proof. intros L. unfold parse_body; destruct (_ && _) eqn:E; try discriminate. intros [= <-].
  apply andb_true_iff in E as [G W]. split; [now apply parsed_typed|].
  split; [now apply good_exact|now apply equal_bytes_spec]. Qed.
Lemma blocks_disjoint a b : a mod 4096 = 0 -> b mod 4096 = 0 -> a <> b ->
  a + 4096 <= b \/ b + 4096 <= a.
Proof. intros A B H. pose proof (N.div_mod a 4096 ltac:(discriminate)) as X.
  pose proof (N.div_mod b 4096 ltac:(discriminate)) as Y. rewrite A in X; rewrite B in Y; lia. Qed.

Inductive role := Cat | Alloc | Life.
Definition by_role rs k := match k with Cat=>catalog rs | Alloc=>allocator rs | Life=>lifecycle rs end.
Definition roles := [Cat;Alloc;Life].
Definition pairs := [(Cat,Alloc);(Cat,Life);(Alloc,Life)].
Definition distinct rs ab := negb (addr (by_role rs (fst ab)) =? addr (by_role rs (snd ab))).
Lemma executable_guards hi g rs :
  forallb (fun k => allowed hi g (by_role rs k)) roles && forallb (distinct rs) pairs = true <-> good hi g rs.
Proof. rewrite <- good_exact. unfold roles,pairs,distinct,separate,all3; cbn [forallb fst snd by_role];
  rewrite !andb_true_iff; tauto. Qed.
