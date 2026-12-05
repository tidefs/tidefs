(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia.
Import ListNotations.

(* Numeric digits are binary naturals restricted to the octet range. *)
Definition octets := Forall (fun n => (n < 256)%N).
Fixpoint bound n : N := match n with 0 => 1 | S k => 256 * bound k end.
Fixpoint put n (x : N) : list N := match n with
 | 0 => [] | S k => (x mod 256)%N :: put k (x/256)%N end.
Fixpoint get (xs : list N) : N := match xs with
 | [] => 0 | x::rest => x + 256 * get rest end.
Lemma put_length n x : length (put n x) = n.
Proof. revert x; induction n; intros; simpl; auto. Qed.
Lemma put_octets n x : octets (put n x).
Proof. revert x; induction n; intros x; [constructor|]. cbn [put]. constructor; [apply N.mod_lt; discriminate|apply IHn]. Qed.
Lemma get_put n x : (x < bound n)%N -> get (put n x) = x.
Proof. revert x; induction n; intros x B; [cbn [put get bound] in *; lia|].
  cbn [put get bound] in *. rewrite IHn by (apply N.Div0.div_lt_upper_bound; assumption).
  pose proof (N.div_mod x 256 ltac:(discriminate)); lia. Qed.
Lemma put_get xs : octets xs -> put (length xs) (get xs) = xs.
Proof. induction 1 as [|x xs X Xs IH]; [reflexivity|]. cbn [length get put].
  replace (256 * get xs)%N with (get xs * 256)%N by apply N.mul_comm.
  rewrite N.Div0.mod_add, N.div_add by discriminate. rewrite N.mod_small, N.div_small by assumption.
  cbn [N.add]. now rewrite IH. Qed.

Inductive field := Ord | Offset | Allocation | Revision | PayloadLen | Kind | Digest.
Definition width f := match f with Ord | Offset | Allocation | Revision => 8
 | PayloadLen | Kind => 4 | Digest => 32 end.
Definition ref_fields := [Offset;Allocation;Revision;PayloadLen;Kind;Digest].
Definition fields := Ord :: ref_fields.
Definition span fs := fold_right (fun f n => width f + n) 0 fs.
Definition same (a b : field) : bool := match a,b with
 | Ord,Ord | Offset,Offset | Allocation,Allocation | Revision,Revision | PayloadLen,PayloadLen
 | Kind,Kind | Digest,Digest => true | _,_ => false end.
Fixpoint position fs f := match fs with [] => 0 | a::rest =>
  if same a f then 0 else width a + position rest f end.
Definition slice fs (bytes : list N) f := firstn (width f) (skipn (position fs f) bytes).
Definition pack fs (parts : field -> list N) := flat_map parts fs.
Definition shaped (parts : field -> list N) := forall f, length (parts f) = width f.
Lemma same_spec a b : same a b = true <-> a=b.
Proof. destruct a,b; simpl; intuition congruence. Qed.
Lemma slices_inverse fs p f : NoDup fs -> shaped p -> In f fs -> slice fs (pack fs p) f = p f.
Proof. intros No W; induction No as [|a rest NotIn No IH]; simpl; [tauto|]. intros InF.
  destruct (same a f) eqn:E.
  - apply same_spec in E; subst. unfold slice,pack; cbn [position flat_map]; rewrite (proj2 (same_spec f f) eq_refl).
    simpl. rewrite firstn_app, W, Nat.sub_diag. simpl. rewrite app_nil_r. rewrite <- W. apply firstn_all.
  - destruct InF as [->|H]; [rewrite (proj2 (same_spec f f) eq_refl) in E; discriminate|].
    unfold slice,pack; cbn [position flat_map]; rewrite E, skipn_app, W.
    rewrite skipn_all2 by (rewrite W; lia). simpl. replace (width a + position rest f - width a) with (position rest f) by lia. now apply IH.
Qed.
Lemma field_coverage f : In f fields.
Proof. destruct f; simpl; tauto. Qed.
Lemma fields_unique : NoDup fields.
Proof. repeat (apply NoDup_cons; [simpl; intuition discriminate|]); apply NoDup_nil. Qed.
Example row_width : span fields = 72 := eq_refl.
Example reference_width : span ref_fields = 64 := eq_refl.

Record row := R { ordinal:N; offset:N; allocation:N; revision:N; payload_len:N; kind:N; digest:list N }.
Definition scalar r f := match f with Ord => ordinal r | Offset => offset r | Allocation => allocation r
 | Revision => revision r | PayloadLen => payload_len r | Kind => kind r | Digest => 0%N end.
Definition parts r f := match f with Digest => digest r | _ => put (width f) (scalar r f) end.
Definition fits r := (forall f, (scalar r f < bound (width f))%N) /\ length (digest r) = 32.
Definition encode r := pack fields (parts r).
Definition parse b := let read f := get (slice fields b f) in
  R (read Ord) (read Offset) (read Allocation) (read Revision) (read PayloadLen) (read Kind) (slice fields b Digest).
Lemma parts_shaped r : fits r -> shaped (parts r).
Proof. intros [_ D] f; destruct f; cbn [parts]; first [apply put_length|exact D]. Qed.
Lemma parse_encode r : fits r -> parse (encode r) = r.
Proof. intros F. assert (C : forall f, slice fields (encode r) f = parts r f).
  { intro f; apply slices_inverse; auto using fields_unique,field_coverage,parts_shaped. }
  unfold parse; repeat rewrite C. destruct F as [B D]. destruct r; unfold parts,scalar in *; cbn beta iota in *.
  f_equal; apply get_put; [apply (B Ord)|apply (B Offset)|apply (B Allocation)|apply (B Revision)|apply (B PayloadLen)|apply (B Kind)]. Qed.
Lemma pack_length fs p : shaped p -> length (pack fs p) = span fs.
Proof. intro W; induction fs; simpl; auto. rewrite length_app,W,IHfs; reflexivity. Qed.

(* Reject malformed rows, never interpret them as sparse entries. All file
   slices already consist of octets. Parent identity and physical reachability
   are checked by the caller; no checksum or ownership property assumed here. *)
Inductive test := Increasing | Virgin | Nonzero | AtMostParent | WithinProfile | DataKind | InVolume | CanonicalLen.
Definition guards := [Increasing;Virgin;Nonzero;AtMostParent;WithinProfile;DataKind;InVolume;CanonicalLen].
Record context := C { prev:option N; parent:N; capacity:N; chunk:N }.
Definition advance c r := C (Some (ordinal r)) (parent c) (capacity c) (chunk c).
Definition holds c r t := match t with
 | Increasing => match prev c with None => true | Some n => (n <? ordinal r)%N end
 | Virgin => (allocation r =? 1)%N | Nonzero => (0 <? revision r)%N
 | AtMostParent => (revision r <=? parent c)%N | WithinProfile => (payload_len r <=? chunk c)%N
 | DataKind => (kind r =? 1)%N
 | InVolume => (ordinal r * chunk c <? capacity c)%N
 | CanonicalLen => (payload_len r =? N.min (chunk c) (capacity c - ordinal r * chunk c))%N end.
Definition admissible c r := (match prev c with None => True | Some n => (n < ordinal r)%N end) /\
  allocation r = 1%N /\ (0 < revision r <= parent c)%N /\ (payload_len r <= chunk c)%N /\ kind r = 1%N /\
  (ordinal r * chunk c < capacity c)%N /\ payload_len r = N.min (chunk c) (capacity c - ordinal r * chunk c).
Lemma guards_spec c r : forallb (holds c r) guards = true <-> admissible c r.
Proof. unfold admissible,guards. cbn [forallb holds]. destruct (prev c);
 repeat rewrite Bool.andb_true_iff; repeat rewrite N.eqb_eq; repeat rewrite N.ltb_lt; repeat rewrite N.leb_le; tauto. Qed.
Definition decode c b := let r := parse b in
  if andb (length b =? span fields) (forallb (holds c r) guards) then Some r else None.
Theorem decode_exact c b r : decode c b = Some r <-> length b = span fields /\ parse b = r /\ admissible c r.
Proof. unfold decode. destruct (andb _ _) eqn:T.
  - apply Bool.andb_true_iff in T as [L A]. apply Nat.eqb_eq in L; apply guards_spec in A.
    split; [intros [= <-]; auto|intros [_ [<- _]]; reflexivity].
  - split; [discriminate|]. intros [L [<- A]]. apply guards_spec in A.
    apply Nat.eqb_eq in L; rewrite L,A in T; discriminate.
Qed.
Fixpoint read_rows c bs := match bs with [] => Some [] | b::rest =>
  match decode c b with None => None | Some r => option_map (cons r) (read_rows (advance c r) rest) end end.
Inductive accepted : context -> list row -> Prop :=
 | empty c : accepted c []
 | more c r rs : fits r -> admissible c r -> accepted (advance c r) rs -> accepted c (r::rs).
Theorem map_roundtrip c rs : accepted c rs -> read_rows c (map encode rs) = Some rs.
Proof. induction 1; simpl; auto. assert (D: decode c (encode r) = Some r).
  { apply decode_exact; split; [apply pack_length, parts_shaped|split; [apply parse_encode|]]; assumption. }
  now rewrite D,IHaccepted. Qed.
Theorem no_skipped_rows c bs rs : read_rows c bs = Some rs -> length bs = length rs /\
  map parse bs = rs.
Proof. revert c rs; induction bs as [|b bs IH]; intros c rs; simpl; [intros [= <-]; auto|].
  destruct (decode c b) as [r|] eqn:D; try discriminate. destruct (read_rows (advance c r) bs) as [l|] eqn:E;
  simpl; try discriminate. intros [= <-]. apply IH in E as [-> <-]. apply decode_exact in D as [_ [-> _]]; auto. Qed.

(* The adapter uses checked_mul on u64. No mathematically valid start is
   lost to overflow, even for the largest representable capacity. *)
Lemma valid_product_fits c r max : (capacity c <= max)%N -> admissible c r ->
  (ordinal r * chunk c <= max)%N.
Proof. unfold admissible; intuition lia. Qed.
