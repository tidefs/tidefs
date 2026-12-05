(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool Lia.
Require SparseRead VolumePublication VolumeMapWrite TakeoverReceipt VolumeCut GenesisScan Row RootCatalog RootHeader RootReferences Frame FilesystemTrace.
Import ListNotations.
Inductive block := Hole | Data (verified:option(list N)).
Definition at_byte b n := match b with Hole=>Some 0%N|Data None=>None|Data (Some bs)=>nth_error bs n end.
Definition expose b off count := match b with Hole=>Some(repeat 0%N count)|Data None=>None|Data (Some bs)=>if off+count<=?length bs then Some(firstn count (skipn off bs)) else None end.
Lemma indices0 (bs:list N) start n : SparseRead.collect (map (nth_error bs) (seq start n))=
 if start+n<=?length bs then Some(firstn n (skipn start bs)) else if n=?0 then Some [] else None.
Proof. revert start n;induction bs as [|a bs IH];intros start n.
 - destruct n as [|n];[destruct start;reflexivity|]. cbn [seq map SparseRead.collect length];destruct start;reflexivity.
 - destruct start as [|s],n as [|n];try (cbn [seq map SparseRead.collect firstn];destruct (_<=?_);reflexivity).
   + cbn [seq map SparseRead.collect nth_error length Nat.add Nat.leb firstn skipn].
     assert (M:map (nth_error (a::bs)) (seq 1 n)=map (nth_error bs) (seq 0 n)).
     { rewrite <- (seq_shift n 0);rewrite map_map;reflexivity. } rewrite M,IH;cbn [skipn Nat.add];destruct (n<=?length bs) eqn:E,n;cbn in *;congruence.
   + rewrite <- (seq_shift (S n) s),map_map;exact (IH s (S n)). Qed.
Lemma constant_cells {A} (x:A) start n : map (fun _=>x) (seq start n)=repeat x n.
Proof. revert start;induction n;intro;cbn;auto;now rewrite IHn. Qed.
Lemma piece_exact b off count : 0<count -> expose b off count=SparseRead.collect (map (at_byte b) (seq off count)).
Proof. intros C;destruct b as [|[bs|]].
 - change (Some(repeat 0%N count)=SparseRead.collect(map (fun _:nat=>Some 0%N) (seq off count)));rewrite constant_cells,SparseRead.collect_zeros;reflexivity.
 - change ((if off+count<=?length bs then Some(firstn count (skipn off bs)) else None)=SparseRead.collect(map (nth_error bs) (seq off count)));rewrite indices0;destruct (_<=?_),count;try reflexivity;lia.
 - destruct count;[lia|reflexivity]. Qed.
Definition take_with {T} (sub meet rem:T->T->T) page pos count := meet count (sub page (rem pos page)).
Definition take := take_with Nat.sub Nat.min Nat.modulo.
Definition byte read page pos:=at_byte (read (pos/page)) (pos mod page).
Lemma segment read page pos n : 0<page -> n<=page-pos mod page ->
 map (byte read page) (seq pos n)=map (at_byte (read (pos/page))) (seq (pos mod page) n).
Proof. intros P B;apply nth_error_ext;intro j;rewrite !nth_error_map,!nth_error_seq;destruct (Nat.ltb_spec j n);[|reflexivity];cbn [option_map];unfold byte.
 pose proof (Nat.div_mod pos page ltac:(lia));pose proof (Nat.mod_upper_bound pos page ltac:(lia));assert (A:pos mod page+j<page) by lia.
 rewrite <- (Nat.div_unique (pos+j) page (pos/page) (pos mod page+j) A ltac:(lia)), <- (Nat.mod_unique (pos+j) page (pos/page) (pos mod page+j) A ltac:(lia));reflexivity. Qed.
Fixpoint read_loop fuel read page pos count := match count with 0=>Some []|S _=>match fuel with 0=>None |S f=>let n:=take page pos count in
 match expose (read (pos/page)) (pos mod page) n with None=>None|Some bs=>option_map (app bs) (read_loop f read page (pos+n) (count-n)) end end end.
Theorem range_exact read page pos count fuel : 0<page -> count<=fuel -> read_loop fuel read page pos count=SparseRead.collect (map (byte read page) (seq pos count)).
Proof. intros Pg;revert pos count;induction fuel as [|f IH];intros pos [|k] B;try reflexivity;try lia.
 cbn [read_loop];set (n:=take page pos (S k));assert (N:0<n /\ n<=S k /\ n<=page-pos mod page) by (unfold n,take,take_with;pose proof (Nat.mod_upper_bound pos page ltac:(lia));lia).
 replace (seq pos (S k)) with (seq pos n ++ seq (pos+n) (S k-n)) by (rewrite <- seq_app;f_equal;lia);rewrite map_app,SparseRead.collect_app,(segment read page pos n Pg ltac:(lia)),<-(piece_exact (read (pos/page)) (pos mod page) n ltac:(lia)). rewrite IH by lia;destruct (expose _ _ _), (SparseRead.collect (map _ (seq (pos+n) _)));reflexivity. Qed.
Section Held.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (size next:N) (ctx:RootHeader.context) (eqe:forall a b:VolumeMapWrite.entry,{a=b}+{a<>b}).
Definition source cache i := match VolumeMapWrite.lookup (N.of_nat i) cache with None=>Hole|Some e=>Data(FilesystemTrace.fetch hash disk (RootCatalog.who ctx) size (VolumeMapWrite.place e)) end.
Definition serve links even p b x y old roots stamp id cap cache page pos count := let new:=TakeoverReceipt.successor old roots stamp in
 match TakeoverReceipt.gather links (VolumeCut.version new) even p b x y with GenesisScan.Retained _=>if TakeoverReceipt.joined andb (TakeoverReceipt.pair_ok p b old) (TakeoverReceipt.pair_ok x y new) && VolumePublication.preview eqe hash disk size next ctx roots id cap cache [] then read_loop count (source cache) page pos count else None | _=>None end.
Theorem selected_bytes links even p b x y old roots stamp id cap cache page pos count bs : let new:=TakeoverReceipt.successor old roots stamp in
 VolumeCut.version old<VolumeCut.version new -> 0<page -> Forall (fun e=>Row.fits (VolumeMapWrite.row e)) cache -> serve links even p b x y old roots stamp id cap cache page pos count=Some bs ->
 TakeoverReceipt.gather links (VolumeCut.version new) even p b x y=GenesisScan.Retained [old;new] /\ exists es actual,
 RootCatalog.load hash disk size ctx roots=Some es /\ VolumePublication.mapped hash disk size ctx es (SelectedFile.revision new) id=Some actual /\
 SparseRead.collect (map (byte (source actual) page) (seq pos count))=Some bs.
Proof. intros new G Pg Fit;unfold serve;fold new;destruct (TakeoverReceipt.gather _ _ _ _ _ _ _) as [err|rs] eqn:S;try discriminate;unfold TakeoverReceipt.joined;destruct (_ && _) eqn:C;try discriminate;apply Bool.andb_true_iff in C as [C V];apply Bool.andb_true_iff in C as [P Q];pose proof (TakeoverReceipt.gathered _ _ _ _ _ _ _ _ _ _ G P Q S) as ->.
 destruct (VolumePublication.preview_catalog _ _ _ _ _ _ _ _ _ _ _ Fit V) as (es&L&M&_);rewrite range_exact by lia;intro R;split;auto;exists es,cache;auto. Qed.
End Held.
Theorem range_fault read page pos n : 0<page -> read_loop n read page pos n=None <-> exists q,pos<=q<pos+n /\ byte read page q=None.
Proof. intro P;rewrite range_exact by lia;rewrite SparseRead.collect_fault,in_map_iff;split;intros (q&A&B);exists q;rewrite in_seq in *;intuition congruence. Qed.
Lemma hole_bytes read page pos n : 0<page -> (forall q,pos<=q<pos+n -> read (q/page)=Hole) -> read_loop n read page pos n=Some(repeat 0%N n).
Proof. intros P H;rewrite range_exact by lia;replace (map _ _) with (map (fun _:nat=>Some 0%N) (seq pos n));[rewrite constant_cells,SparseRead.collect_zeros;reflexivity|]. apply map_ext_in;intros q I;unfold byte;rewrite H;[reflexivity|now apply in_seq]. Qed.
