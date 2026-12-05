(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Lia.
Require Import FileMapWire SparseRow EditRows FileRevision.
Require Row Catalog Leaf.
Import ListNotations.

(* The physical carrier is a slice of u8; the arithmetic models use lists
   of binary naturals. Octet bounds matter for the inverse of little endian. *)
Definition window (b:list N) p n := firstn n (skipn p b).
Lemma window_size b p n : p+n<=length b -> length (window b p n)=n.
Proof. unfold window; rewrite length_firstn,length_skipn; lia. Qed.
Lemma cut_octets b p n : Row.octets b -> Row.octets (window b p n).
Proof. intro H. unfold Row.octets in *. rewrite <-(firstn_skipn p b) in H.
 apply Forall_app in H as [_ H]. rewrite <-(firstn_skipn n (skipn p b)) in H at 1.
 apply Forall_app in H; exact (proj1 H). Qed.
Lemma firstn_join {T} p n (b:list T) : firstn p b ++ firstn n (skipn p b)=firstn (p+n) b.
Proof. revert b; induction p; intros [|x xs]; cbn; try reflexivity; [now rewrite firstn_nil|now rewrite IHp]. Qed.
Lemma window_join b p n k : window b p n ++ window b (p+n) k=window b p (n+k).
Proof. unfold window. rewrite Nat.add_comm,<-skipn_skipn,firstn_join; reflexivity. Qed.
Lemma join_fields b p n k xs : window b p n ++ (window b (p+n) k ++ xs)=window b p (n+k) ++ xs.
Proof. rewrite app_assoc,window_join; reflexivity. Qed.
Lemma window_all b n : length b=n -> window b 0 n=b.
Proof. intros <-; apply firstn_all. Qed.
Lemma encoded_scalar b p n : Row.octets b -> p+n<=length b ->
 Row.put n (Row.get (window b p n))=window b p n.
Proof. intros O W. rewrite <-(window_size _ _ _ W) at 1. apply Row.put_get,cut_octets,O. Qed.

Theorem ref_bytes_exact b i : Row.octets b -> length b=stride -> Catalog.ref_encode (position (Catalog.ref_parse b) i)=b.
Proof. intros O L. change (length b=64) in L.
 change (Row.put 8 (Row.get (window b 0 8)) ++ Row.put 8 (Row.get (window b 8 8)) ++
   Row.put 8 (Row.get (window b 16 8)) ++ Row.put 4 (Row.get (window b 24 4)) ++
   Row.put 4 (Row.get (window b 28 4)) ++ window b 32 32 ++ []=b).
 rewrite app_nil_r. repeat rewrite encoded_scalar by (assumption||lia).

 rewrite (join_fields b 0 8 8), (join_fields b 0 16 8), (join_fields b 0 24 4), (join_fields b 0 28 4). etransitivity; [exact (window_join b 0 32 32)|now apply window_all]. Qed.
Lemma unpack_exact b : length b=stride -> bytes (unpack b)=b.
Proof. intros L. change (window b 0 24 ++ window b 24 4 ++ window b 28 4 ++ window b 32 32=b).
 rewrite (join_fields b 0 24 4), (join_fields b 0 28 4). etransitivity; [exact (window_join b 0 32 32)|now apply window_all]. Qed.
Theorem slot_bytes_exact birth parent i last b c : Row.octets b -> length b=stride ->
 decode_slot birth parent i last b=Some c -> wire c=b.
Proof. intros O L. unfold decode_slot; cbv zeta. destruct (classify (unpack b)); try discriminate.
 - destruct (decode_hole _ _ _) as [w|] eqn:H; cbn [option_map]; try discriminate.
   intros [= <-]. cbn [wire]; rewrite N2Nat.id. apply unique_hole in H as [E _].
   + rewrite <-E; now apply unpack_exact.
   + change (length (window b 24 4)=4); apply window_size; change (length b=64) in L; lia.
   + apply (cut_octets b 24 4 O).
 - destruct (Catalog.ref_decode _ _ _ b) as [r|] eqn:R; try discriminate.
   destruct (check _ _ _); try discriminate. destruct (span _ _ _); try discriminate.
   intros [= <-]. apply Catalog.ref_decode_exact in R as [_ [<- _]]. now apply ref_bytes_exact.
Qed.
Lemma decoded_rows_exact birth parent i rs cs : Forall Row.octets rs -> Leaf.uniform stride rs ->
 read_slots birth parent i rs=Some cs -> map wire cs=rs.
Proof. revert i cs; induction rs as [|r rs IH]; intros i cs Oct U; cbn [read_slots].
 - intros [= <-]; reflexivity.
 - inversion Oct; inversion U; subst. destruct (decode_slot _ _ _ _ _) as [c|] eqn:E; try discriminate.
   destruct (read_slots _ _ _ _) as [tail|] eqn:T; try discriminate. intros [= <-]; cbn [map].
   f_equal; [eapply slot_bytes_exact|eapply IH]; eassumption. Qed.
Theorem reencode_accepted birth parent b cs : Row.octets b -> decode_map birth parent b=Some cs -> encode_map cs=b.
Proof. intros O A. apply accepted_leaf_exact in A as [rs [-> [U [_ [R _]]]]].
 unfold Leaf.encode in O. apply Forall_app in O as [_ O]; apply Forall_concat in O.
 unfold encode_map; now rewrite (decoded_rows_exact _ _ _ _ _ O U R). Qed.
Corollary no_wire_alias b d p q h k cs : Row.octets b -> Row.octets d ->
 decode_map p h b=Some cs -> decode_map q k d=Some cs -> b=d.
Proof. intros B D X Y; rewrite <-(reencode_accepted _ _ _ _ B X); now apply (reencode_accepted _ _ _ _ D Y). Qed.

(* The recovery loop knows the row count up front, before any child reads. *)
Definition more_than {T P} (lt:T->T->P) threshold n := lt threshold n.
Definition minimum (data:bool) := if data then 1 else 0.
Definition allowed_data n (c:desc) := match c with Data _=>more_than Nat.ltb (minimum true) n | Hole _=>true end.
Theorem streaming_form cs : andb (more_than Nat.ltb (minimum false) (length cs)) (forallb (allowed_data (length cs)) cs)=map_form cs.
Proof. assert (All: forall xs n, 2<=n -> forallb (allowed_data n) xs=true).
 { intros xs n N; apply forallb_forall; intros [] _; [apply Nat.ltb_lt; cbn [minimum]; lia|reflexivity]. }
 destruct cs as [|c [|d rest]]; [reflexivity|destruct c;reflexivity|]. rewrite All by (cbn;lia); destruct c; reflexivity. Qed.

Definition scan_slot n c tail := if allowed_data n c then option_map (cons c) tail else None.
Fixpoint scan n birth parent i (rs:list (list N)) := match rs with []=>Some [] | r::rest=>
 match decode_slot birth parent i (match rest with []=>true|_=>false end) r with
 | Some c=>scan_slot n c (scan n birth parent (S i) rest) | None=>None end end.
Lemma scan_refines n birth parent i rs : scan n birth parent i rs =
 match read_slots birth parent i rs with Some cs=>if forallb (allowed_data n) cs then Some cs else None | None=>None end.
Proof. revert i; induction rs; intro i; cbn [scan read_slots forallb]; [reflexivity|].
 rewrite IHrs. destruct (decode_slot _ _ _ _ _) as [c|]; [|reflexivity].
 unfold scan_slot. destruct (read_slots _ _ _ _) as [cs|]; cbn [option_map forallb];
 destruct (allowed_data n c); cbn; try reflexivity. destruct (forallb _ _); reflexivity. Qed.
Lemma read_count birth parent i rs cs : read_slots birth parent i rs=Some cs -> length cs=length rs.
Proof. revert i cs; induction rs; intros i cs; cbn [read_slots]; [intros [= <-];reflexivity|].
 destruct (decode_slot _ _ _ _ _); try discriminate; destruct (read_slots _ _ _ _) eqn:T; try discriminate.
 intros [= <-]; cbn [length]; f_equal; eapply IHrs,T. Qed.
Definition stream_map birth parent b := match Leaf.decode max file_tag stride b with Some rs=>
 let n:=length rs in if more_than Nat.ltb (minimum false) n then scan n birth parent 0 rs else None | None=>None end.
Theorem stream_exact birth parent b : stream_map birth parent b=decode_map birth parent b.
Proof. unfold stream_map,decode_map; destruct (Leaf.decode _ _ _ _) as [rs|]; [|reflexivity].
 rewrite scan_refines. destruct (read_slots _ _ _ _) as [cs|] eqn:R.
 - rewrite <-(read_count _ _ _ _ _ R),<-streaming_form. destruct (more_than _ _ _); reflexivity.
 - destruct (more_than _ _ _); reflexivity. Qed.
Corollary stream_bytes_exact birth parent b cs : Row.octets b -> stream_map birth parent b=Some cs -> encode_map cs=b.
Proof. rewrite stream_exact; apply reencode_accepted. Qed.
