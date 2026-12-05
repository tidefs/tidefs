(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.Byte Bool.Bool NArith List PeanoNat Lia.
Import ListNotations.
Local Open Scope N_scope.

(* Little endian over octets, not unbounded integers supplied by the decoder. *)
Definition octets := list byte.
Definition low n := match Byte.of_N (n mod 256) with Some b => b | None => x00 end.
Fixpoint encode_le (k : nat) n : octets := match k with
| O => [] | S k => low n :: encode_le k (n / 256) end.
Fixpoint decode_le (xs : octets) : N := match xs with
| [] => 0 | b::tl => Byte.to_N b + 256 * decode_le tl end.
Fixpoint capacity k : N := match k with O => 1 | S k => 256 * capacity k end.
Lemma low_value n : Byte.to_N (low n) = n mod 256.
Proof. unfold low; destruct (Byte.of_N _) eqn:B; [now apply Byte.to_of_N|].
  apply Byte.of_N_None_iff in B; pose proof (N.mod_lt n 256 ltac:(discriminate)); lia. Qed.
Lemma le_width k n : length (encode_le k n) = k.
Proof. revert n; induction k; intro n; cbn [encode_le length]; auto. Qed.
Lemma le_roundtrip k n : n < capacity k -> decode_le (encode_le k n) = n.
Proof. revert n; induction k; intros n H.
  - cbn [capacity] in H; cbn [encode_le decode_le]; lia.
  - cbn [capacity] in H. cbn [encode_le decode_le]. rewrite low_value, IHk by (now apply N.Div0.div_lt_upper_bound).
    pose proof (N.div_mod n 256 ltac:(discriminate)); lia.
Qed.
Lemma le_bounded xs : decode_le xs < capacity (length xs).
Proof. induction xs as [|b tl IH]; cbn [length decode_le capacity]; [reflexivity|].
  pose proof (Byte.to_N_bounded b); lia. Qed.
Example word_limit : capacity 8 = 18446744073709551616. Proof. reflexivity. Qed.

Record context := Ctx {pool : octets; member : octets; config : octets}.
Record header := Header {generation : N; parent : octets}.
Inductive field := Literal (bs : octets) | Pool | Member | Generation | Previous | Parent | Config.
Definition width f : nat := match f with Literal bs=>length bs | Pool|Member=>16 | Generation|Previous=>8 | Parent|Config=>32 end.
Definition leading := [Literal [x54;x49;x44;x45;x52;x4f;x4f;x54];
  Literal (encode_le 2 1); Literal (repeat x00 6); Pool; Member; Literal (encode_le 8 1)].
Definition schema := leading ++ [Generation;Previous;Parent;Config].
Definition extent := fold_right (fun f n => (width f + n)%nat) O.
Definition gen_at := extent leading.
Definition parent_at := (gen_at + width Generation + width Previous)%nat.
Lemma wire_offsets : gen_at = 56%nat /\ parent_at = 72%nat /\ extent schema = 136%nat.
Proof. repeat split; reflexivity. Qed.
Definition bytes c h f := match f with Literal v => v | Pool => pool c | Member => member c
  | Generation => encode_le 8 (generation h) | Previous => encode_le 8 (generation h - 1)
  | Parent => parent h | Config => config c end.
Definition encode c h := flat_map (bytes c h) schema.
Definition sized c := length (pool c) = 16%nat /\ length (member c) = 16%nat /\ length (config c) = 32%nat.
Definition slice (at_ count : nat) (xs : octets) := firstn count (skipn at_ xs).
Definition observed xs := Header (decode_le (slice gen_at 8 xs)) (slice parent_at 32 xs).
Definition zero_parent := repeat x00 32.
Definition equal_bytes (a b : octets) := if list_eq_dec Byte.byte_eq_dec a b then true else false.
Lemma equal_bytes_spec a b : equal_bytes a b = true <-> a=b.
Proof. unfold equal_bytes; destruct (list_eq_dec _ _ _); intuition discriminate. Qed.
Definition legal parity h := 0 < generation h < capacity 8 /\ generation h mod 2 = parity /\
  length (parent h) = 32%nat /\ (generation h = 1 -> parent h = zero_parent).
Definition accept parity h := negb (generation h =? 0) && (generation h mod 2 =? parity) &&
  (negb (generation h =? 1) || equal_bytes (parent h) zero_parent).
Definition parse c parity xs := let h := observed xs in
  if accept parity h && equal_bytes (firstn (extent schema) xs) (encode c h) then Some h else None.

Lemma fields_width c h fs : sized c -> length (parent h) = 32%nat -> length (flat_map (bytes c h) fs) = extent fs.
Proof. intros [P [M C]] H; induction fs; [reflexivity|].
  cbn [flat_map extent fold_right]; rewrite app_length, IHfs; destruct a; cbn [bytes width]; rewrite ?le_width; congruence.
Qed.
Lemma skip_segment a b : skipn (length a) (a ++ b : octets) = b.
Proof. rewrite skipn_app, skipn_all, Nat.sub_diag; reflexivity. Qed.
Lemma first_segment a b : firstn (length a) (a ++ b : octets) = a.
Proof. rewrite firstn_app, firstn_all, Nat.sub_diag, app_nil_r; reflexivity. Qed.
Lemma slice_field pre field rest at_ count : length pre = at_ -> length field = count ->
  slice at_ count (pre ++ field ++ rest) = field.
Proof. intros <- <-. unfold slice. rewrite skip_segment. apply first_segment. Qed.
Lemma read_fields c h suffix : sized c -> length (parent h) = 32%nat -> generation h < capacity 8 ->
  observed (encode c h ++ suffix) = h.
Proof.
  intros S H G. set (pre := flat_map (bytes c h) leading).
  assert (W : length pre = gen_at) by (apply fields_width; assumption).
  set (gg := encode_le 8 (generation h)). set (pg := encode_le 8 (generation h-1)).
  assert (F : encode c h ++ suffix = pre ++ gg ++ pg ++ parent h ++ config c ++ suffix).
  { unfold encode, schema, pre, gg, pg; rewrite flat_map_app; cbn [flat_map bytes];
    now rewrite !app_nil_r, <- !app_assoc. }
  unfold observed. rewrite F, (slice_field pre gg _ _ _ W (le_width _ _)).
  assert (L : length (pre ++ gg ++ pg) = parent_at).
  { unfold parent_at, gg, pg; rewrite !app_length,!le_width,W; cbn [width]; lia. }
  rewrite (app_assoc gg pg (parent h ++ config c ++ suffix)), (app_assoc pre (gg++pg) (parent h++config c++suffix)).
  rewrite (slice_field _ _ _ _ _ L H); unfold gg; rewrite le_roundtrip by exact G. destruct h; reflexivity.
Qed.

Lemma accept_legal parity h : generation h < capacity 8 -> length (parent h) = 32%nat ->
  accept parity h = true <-> legal parity h.
Proof. intros Bound Width. unfold accept,legal. rewrite !andb_true_iff, orb_true_iff,
  !negb_true_iff, !N.eqb_neq, N.eqb_eq, equal_bytes_spec.
  destruct (N.eq_dec (generation h) 1); intuition lia. Qed.
Lemma slice_width pos n xs : (pos+n <= length xs)%nat -> length (slice pos n xs) = n.
Proof. intro H. unfold slice. rewrite firstn_length, skipn_length. lia. Qed.

(* This is a fixed prefix of a full sector. Soundness rules out malleable
   reserved bytes, wrong identities, and noncanonical predecessor words.
   Completeness rules out an implementation which simply refuses every root. *)
Theorem parse_exact c parity xs h : sized c -> (extent schema <= length xs)%nat ->
  (parse c parity xs = Some h <-> legal parity h /\ exists rest, xs = encode c h ++ rest).
Proof.
  intros S L; change (136 <= length xs)%nat in L; split.
  - unfold parse; destruct (_ && _) eqn:T; try discriminate. intros [= <-].
    apply andb_true_iff in T as [A B]. apply equal_bytes_spec in B.
    assert (G : length (slice gen_at 8 xs) = 8%nat) by (apply slice_width; change (64 <= length xs)%nat; lia).
    assert (P : length (slice parent_at 32 xs) = 32%nat) by (apply slice_width; change (104 <= length xs)%nat; lia).
    split. apply accept_legal; [change (decode_le (slice gen_at 8 xs) < capacity 8); rewrite <- G at 2; apply le_bounded|exact P|exact A].
    exists (skipn (extent schema) xs); rewrite <- B; symmetry; apply firstn_skipn.
  - intros [H [rest ->]]. destruct H as [[Pos Bound] [Parity [Width Genesis]]].
    unfold parse; rewrite (read_fields c h rest S Width Bound).
    assert (A : accept parity h = true) by (apply accept_legal; [exact Bound|exact Width|unfold legal; tauto]).
    rewrite A. cbn [andb]. assert (W : length (encode c h) = extent schema) by (apply fields_width; assumption).
    rewrite <- W,first_segment. destruct (equal_bytes _ _) eqn:E; [reflexivity|].
    assert (B : equal_bytes (encode c h) (encode c h) = true) by (apply equal_bytes_spec; reflexivity); congruence.
Qed.

Inductive guard := Nonzero | InParity | GenesisParent.
Definition guards := [Nonzero; InParity; GenesisParent].
Definition eval_guard parity h g := match g with Nonzero => negb (generation h =? 0)
| InParity => generation h mod 2 =? parity
| GenesisParent => negb (generation h =? 1) || equal_bytes (parent h) zero_parent end.
Lemma guards_exact parity h : forallb (eval_guard parity h) guards = accept parity h.
Proof. unfold guards,accept; cbn [forallb eval_guard]. now destruct (_ =? 0), (_ =? parity), (_ =? 1), (equal_bytes _ _). Qed.

(* Independent wire obligation: the 8 bytes at absolute offset 64 of every
   accepted sector encode one less than the recovered generation. Checking
   encoder/decoder agreement alone would not detect a change to both. *)
Theorem predecessor_exact c parity xs h : sized c -> (136 <= length xs)%nat ->
  parse c parity xs = Some h -> decode_le (slice 64 8 xs) = generation h - 1.
Proof.
  intros S L P. apply (parse_exact _ _ _ _ S L) in P as [[[_ B] _] [rest ->]].
  set (pre := flat_map (bytes c h) leading ++ encode_le 8 (generation h)).
  assert (W : length pre = 64%nat).
  { unfold pre; rewrite app_length,le_width. unfold leading; cbn [flat_map bytes];
    repeat rewrite app_length; destruct S as [A [M C]]; rewrite A,M; reflexivity. }
  assert (F : encode c h ++ rest = pre ++ encode_le 8 (generation h-1) ++ (parent h ++ config c ++ rest)).
  { unfold encode, schema, pre; rewrite flat_map_app; cbn [flat_map bytes];
    now rewrite !app_nil_r, <- !app_assoc. }
  rewrite F, (slice_field _ _ _ _ _ W (le_width _ _)). apply le_roundtrip; lia.
Qed.
