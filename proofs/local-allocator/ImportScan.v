(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia.
Require Abandoned.
Import ListNotations.

(* Absolute byte positions; stops are exclusive. A set bit is a nonzero byte.
   The seek and exact-read oracles may fail. Neither grants write permission. *)
Definition base cap data stop := stop - Nat.min (stop-data) cap.
Lemma window_progress cap data stop : 0<cap -> data<stop ->
 data<=base cap data stop<stop /\ stop-base cap data stop<=cap.
Proof. unfold base;intros;lia. Qed.
Fixpoint last_set (bs:list bool) : option nat := match bs with []=>None | b::tl=>
 match last_set tl with Some i=>Some (S i) | None=>if b then Some 0 else None end end.
Lemma last_dense bs pos best : Abandoned.dense bs pos best = match last_set bs with
 | Some i=>pos+S i | None=>best end.
Proof. revert pos best;induction bs as [|b tl IH];intros;[reflexivity|]. cbn [last_set Abandoned.dense];rewrite IH;
 destruct (last_set tl),b;simpl;lia. Qed.
Lemma last_bound bs i : last_set bs=Some i -> i<length bs.
Proof. revert i;induction bs as [|b tl IH];cbn;[discriminate|]. destruct (last_set tl) eqn:E;destruct b;intros i H;inversion H;subst;simpl;auto with arith. Qed.

Definition reader := nat->nat->option (list bool).
(* A trace represents the actual (possibly only partially read) extent. The
   chunk visited first is its rightmost window. If that contains a set bit,
   the prefix is not read. A missing read cannot construct a success. *)
Inductive windows (cap:nat) (read:reader) (data best:nat) : nat -> list bool -> nat -> Prop :=
| Empty : windows cap read data best data [] best
| Hit stop off pre chunk i : data<stop -> off=base cap data stop -> length pre=off-data -> length chunk=stop-off ->
 read off (stop-off)=Some chunk -> last_set chunk=Some i ->
 windows cap read data best stop (pre++chunk) (off+S i)
| Miss stop off pre chunk next : data<stop -> off=base cap data stop -> length pre=off-data -> length chunk=stop-off ->
 read off (stop-off)=Some chunk -> last_set chunk=None -> windows cap read data best off pre next ->
 windows cap read data best stop (pre++chunk) next.
Lemma windows_dense cap read data best stop bs next : 0<cap -> windows cap read data best stop bs next ->
 next=Abandoned.dense bs data best /\ stop=data+length bs.
Proof. intros C W;induction W;[simpl;auto| |];rewrite Abandoned.dense_app,last_dense,length_app;
 match goal with H:last_set _=_ |- _ =>rewrite H end;subst off;
 pose proof (window_progress cap data stop C ltac:(lia));split;intuition lia. Qed.
Lemma failed_read cap read data best stop : data<stop ->
 read (base cap data stop) (stop-base cap data stop)=None -> forall bs next, ~windows cap read data best stop bs next.
Proof. intros G E bs next W;inversion W;subst;try lia;congruence. Qed.

Inductive guard := AfterCursor | Ordered | BeforeEnd | Advances | DataOrEnd.
Definition guards := [AfterCursor;Ordered;BeforeEnd;Advances;DataOrEnd].
Definition check cur end_ data stop g := match g with AfterCursor=>cur<=?data | Ordered=>data<=?stop |
 BeforeEnd=>stop<=?end_ | Advances=>cur<?stop | DataOrEnd=>(data<?stop)||(stop=?end_) end%bool.
Definition legal cur end_ data stop := forallb (check cur end_ data stop) guards.
Lemma legal_exact cur end_ data stop : legal cur end_ data stop=true <->
 cur<=data<=stop /\ stop<=end_ /\ cur<stop /\ (data<stop \/ stop=end_).
Proof. unfold legal;cbn [guards forallb check];rewrite !Bool.andb_true_iff,Bool.orb_true_iff,!Nat.leb_le,!Nat.ltb_lt,Nat.eqb_eq;tauto. Qed.
Definition seeker := nat->nat->option (nat*nat).
Inductive visits (cap:nat) (seek:seeker) (read:reader) (end_:nat) : nat->nat->list bool->nat->Prop :=
| Done best : visits cap seek read end_ end_ best [] best
| Run cur best data stop chunk suffix mid next : cur<end_ -> seek cur end_=Some (data,stop) -> legal cur end_ data stop=true ->
 windows cap read data best stop chunk mid -> visits cap seek read end_ stop mid suffix next ->
 visits cap seek read end_ cur best (repeat false (data-cur) ++ chunk ++ suffix) next.
Theorem visits_dense cap seek read end_ cur best bs next : 0<cap -> visits cap seek read end_ cur best bs next ->
 next=Abandoned.dense bs cur best /\ cur+length bs=end_.
Proof. intros C V;induction V;[simpl;auto|]. apply legal_exact in H1. destruct (windows_dense _ _ _ _ _ _ _ C H2) as [W L].
 rewrite !Abandoned.dense_app,Abandoned.dense_hole,repeat_length,!length_app,repeat_length.
 replace (cur+(data-cur)) with data by lia;rewrite <-L,<-W;intuition lia. Qed.
Lemma failed_seek cap seek read end_ cur : cur<end_ -> seek cur end_=None -> forall best bs next, ~visits cap seek read end_ cur best bs next.
Proof. intros C E best bs next V;inversion V;subst;try lia;congruence. Qed.
Theorem exact_frontier cap seek read end_ start bs next width k : 0<cap -> visits cap seek read end_ start start bs next ->
 (Abandoned.align_end width next <= k*S width <-> start<=k*S width /\ forall i,nth_error bs i=Some true -> start+i<k*S width).
Proof. intros C V;destruct (visits_dense _ _ _ _ _ _ _ _ C V) as [-> L];rewrite Abandoned.align_limit;apply Abandoned.dense_limit;lia. Qed.

(* Executable counterparts of the two loops. Fuel only witnesses termination:
   one cursor increases and the other decreases on every recursive step. *)
Definition byte_image := nat->bool.
Definition region (disk:byte_image) a n := map disk (seq a n).
Lemma region_length disk a n : length (region disk a n)=n.
Proof. unfold region;rewrite length_map,length_seq;reflexivity. Qed.
Lemma region_split disk a n m : region disk a (n+m)=region disk a n++region disk (a+n) m.
Proof. unfold region;rewrite seq_app,map_app;reflexivity. Qed.
Definition faithful_read (disk:byte_image) (read:reader) := forall a n bs,read a n=Some bs -> bs=region disk a n.
Definition faithful_holes (disk:byte_image) (seek:seeker) := forall cur end_ data stop,
 seek cur end_=Some (data,stop) -> region disk cur (data-cur)=repeat false (data-cur).
Fixpoint read_windows fuel cap (read:reader) data stop best :=
 if data=?stop then Some best else match fuel with 0=>None | S f=>
 let off:=base cap data stop in match read off (stop-off) with None=>None | Some chunk=>
 match last_set chunk with Some i=>Some (off+S i) | None=>read_windows f cap read data off best end end end.
Fixpoint scan_ranges fuel cap (seek:seeker) (read:reader) cur end_ best :=
 if cur=?end_ then Some best else match fuel with 0=>None | S f=> match seek cur end_ with None=>None | Some (data,stop)=>
 if legal cur end_ data stop then match read_windows (stop-data) cap read data stop best with None=>None |
 Some mid=>scan_ranges f cap seek read stop end_ mid end else None end end.
Definition recover cap seek read start end_ width := if start<=?end_ then
 option_map (Abandoned.align_end width) (scan_ranges (end_-start) cap seek read start end_ start) else None.
Theorem read_windows_sound disk read cap fuel data stop best next : faithful_read disk read -> 0<cap -> data<=stop ->
 read_windows fuel cap read data stop best=Some next -> windows cap read data best stop (region disk data (stop-data)) next.
Proof. intros R C;revert stop best next;induction fuel as [|f IH];intros stop best next B E;cbn [read_windows] in E;
 destruct (data=?stop) eqn:S;try discriminate;try (apply Nat.eqb_eq in S;subst stop;inversion E;subst;rewrite Nat.sub_diag;constructor).
 apply Nat.eqb_neq in S. set (off:=base cap data stop) in *. pose proof (window_progress cap data stop C ltac:(lia)) as P;fold off in P.
 destruct (read off (stop-off)) as [chunk|] eqn:K;try discriminate. pose proof (R _ _ _ K) as Bytes.
 replace (stop-data) with ((off-data)+(stop-off)) by lia;rewrite region_split. replace (data+(off-data)) with off by lia;rewrite <-Bytes.
 destruct (last_set chunk) as [i|] eqn:Last.
 - inversion E;subst next;eapply Hit with (off:=off);[lia|reflexivity|apply region_length|subst chunk;apply region_length|exact K|exact Last].
 - eapply Miss with (off:=off);[lia|reflexivity|apply region_length|subst chunk;apply region_length|exact K|exact Last|eapply IH;[lia|exact E]]. Qed.
Theorem scan_ranges_sound disk read seek cap fuel cur end_ best next : faithful_read disk read -> faithful_holes disk seek -> 0<cap -> cur<=end_ ->
 scan_ranges fuel cap seek read cur end_ best=Some next -> visits cap seek read end_ cur best (region disk cur (end_-cur)) next.
Proof. intros R H C;revert cur best next;induction fuel as [|f IH];intros cur best next B E;cbn [scan_ranges] in E;
 destruct (cur=?end_) eqn:S;try discriminate;try (apply Nat.eqb_eq in S;subst cur;inversion E;subst;rewrite Nat.sub_diag;constructor).
 apply Nat.eqb_neq in S;destruct (seek cur end_) as [[data stop]|] eqn:K;try discriminate.
 destruct (legal cur end_ data stop) eqn:G;try discriminate;pose proof (proj1 (legal_exact _ _ _ _) G) as Order.
 destruct (read_windows (stop-data) cap read data stop best) as [mid|] eqn:W;try discriminate.
 replace (end_-cur) with ((data-cur)+((stop-data)+(end_-stop))) by lia;rewrite !region_split.
 replace (cur+(data-cur)) with data by lia;replace (data+(stop-data)) with stop by lia;rewrite (H _ _ _ _ K).
 eapply Run;[lia|exact K|exact G|eapply read_windows_sound;eauto;lia|apply IH;[lia|exact E]]. Qed.
Theorem import_frontier disk read seek cap start end_ width next : faithful_read disk read -> faithful_holes disk seek -> 0<cap ->
 recover cap seek read start end_ width=Some next -> forall k,
 (next<=k*S width <-> start<=k*S width /\ forall i,nth_error (region disk start (end_-start)) i=Some true -> start+i<k*S width).
Proof. intros R H C;unfold recover;destruct (start<=?end_) eqn:B;try discriminate. apply Nat.leb_le in B.
 destruct (scan_ranges _ _ _ _ _ _ _) as [best|] eqn:E;try discriminate. intros [= <-] k.
 eapply exact_frontier;[exact C|eapply scan_ranges_sound;eauto]. Qed.

(* The witnesses used as fuel cannot cut off a legal run: even the smallest
   nonempty window consumes at least one byte, as does each admitted range. *)
Definition readable (read:reader) := forall a n,exists bs,read a n=Some bs.
Definition seeks (seek:seeker) := forall cur end_, cur<end_ -> exists d h,seek cur end_=Some (d,h) /\ legal cur end_ d h=true.
Lemma windows_available fuel cap read data stop best : 0<cap -> readable read -> data<=stop -> stop-data<=fuel ->
 exists next,read_windows fuel cap read data stop best=Some next.
Proof. intros C R;revert stop best;induction fuel as [|f IH];intros stop best S F;cbn [read_windows];destruct (data=?stop) eqn:E;eauto;
 apply Nat.eqb_neq in E;[lia|]. pose proof (window_progress cap data stop C ltac:(lia)) as P.
 destruct (R (base cap data stop) (stop-base cap data stop)) as [bs ->];destruct (last_set bs);eauto. apply IH;lia. Qed.
Lemma ranges_available fuel cap seek read cur end_ best : 0<cap -> readable read -> seeks seek -> cur<=end_ -> end_-cur<=fuel ->
 exists next,scan_ranges fuel cap seek read cur end_ best=Some next.
Proof. intros C R K;revert cur best;induction fuel as [|f IH];intros cur best S F;cbn [scan_ranges];destruct (cur=?end_) eqn:E;eauto;
 apply Nat.eqb_neq in E;[lia|]. destruct (K cur end_ ltac:(lia)) as (d&h&->&G);rewrite G;apply legal_exact in G.
 destruct (windows_available (h-d) cap read d h best C R ltac:(lia) ltac:(lia)) as [v ->]. apply IH;lia. Qed.

(* Alignment is performed once. A successful bounded scan cannot align past
   an aligned exclusive end; checked u64 arithmetic need not reject a legal
   layout. The earliest candidate limit is specified by import_frontier. *)
Theorem aligned_bounds disk read seek cap start end_ width next : faithful_read disk read -> faithful_holes disk seek -> 0<cap ->
 end_ mod S width=0 -> recover cap seek read start end_ width=Some next -> start<=next<=end_.
Proof. intros R H C A E;assert (Q:=import_frontier _ _ _ _ _ _ _ _ R H C E).
 pose proof (Nat.div_mod end_ (S width) ltac:(lia)) as D;rewrite A,Nat.add_0_r,Nat.mul_comm in D.
 assert (B:start<=end_) by (unfold recover in E;destruct (start<=?end_) eqn:Test;try discriminate;now apply Nat.leb_le).
 assert (Upper:next<=end_). { rewrite D at 1;apply (proj2 (Q _));rewrite <-D;split;auto.
 intros i I;assert (i<length (region disk start (end_-start))) by (apply nth_error_Some;rewrite I;discriminate).
 rewrite region_length in H0;lia. }
 split;auto. unfold recover in E;destruct (start<=?end_);try discriminate. destruct (scan_ranges _ _ _ _ _ _ _) as [best|];try discriminate.
 inversion E;subst next;clear E. destruct best as [|last];unfold Abandoned.align_end in *.
 - exact (proj1 (proj1 (Q 0) (Nat.le_refl 0))).
 - exact (proj1 (proj1 (Q (S (last/S width))) (Nat.le_refl _))). Qed.

(* Shared first-order arithmetic for the source renderer. Monus is only
   rendered as unsigned subtraction in the guarded contexts proved above. *)
Inductive var := Data | Stop | Cap | Offset | Index | Mark | Block.
Inductive expr := V (v:var) | One | Plus (a b:expr) | Minus (a b:expr) | Min (a b:expr) | Div (a b:expr).
Fixpoint eval (env:var->nat) e := match e with V x=>env x | One=>1 | Plus a b=>eval env a + eval env b |
 Minus a b=>eval env a - eval env b | Min a b=>Nat.min (eval env a) (eval env b) | Div a b=>eval env a/eval env b end.
Definition count_expr := Min (Minus (V Stop) (V Data)) (V Cap).
Definition off_expr := Minus (V Stop) count_expr.
Definition hit_expr := Plus (V Offset) (Plus (V Index) One).
Definition blocks_expr := Plus (Div (Minus (V Mark) One) (V Block)) One.
Lemma rendered_window env : eval env off_expr=base (env Cap) (env Data) (env Stop). Proof. reflexivity. Qed.
Lemma rendered_hit env : eval env hit_expr=env Offset+S (env Index). Proof. cbn;lia. Qed.
Lemma rendered_alignment env width : env Mark<>0 -> env Block=S width ->
 eval env blocks_expr*env Block=Abandoned.align_end width (env Mark).
Proof. cbn;intros H ->;destruct (env Mark) as [|n];try contradiction;cbn [Abandoned.align_end];replace (S n-1) with n by lia;rewrite Nat.add_1_r;reflexivity. Qed.

Inductive input_rule := NonemptyBuffer | OrderedInterval | AlignedStart | AlignedEnd.
Definition inputs := [NonemptyBuffer;OrderedInterval;AlignedStart;AlignedEnd].
Definition accepts cap start end_ width t := match t with NonemptyBuffer=>0<?cap | OrderedInterval=>start<=?end_ |
 AlignedStart=>start mod S width =?0 | AlignedEnd=>end_ mod S width=?0 end.
Definition admitted cap start end_ width := forallb (accepts cap start end_ width) inputs.
Lemma admitted_exact cap start end_ width : admitted cap start end_ width=true <->
 0<cap /\ start<=end_ /\ start mod S width=0 /\ end_ mod S width=0.
Proof. unfold admitted;cbn [inputs forallb accepts];rewrite !Bool.andb_true_iff,Nat.ltb_lt,Nat.leb_le,!Nat.eqb_eq;tauto. Qed.
Definition import_scan cap seek read start end_ width := if admitted cap start end_ width then recover cap seek read start end_ width else None.
Theorem checked_import disk read seek cap start end_ width next : faithful_read disk read -> faithful_holes disk seek ->
 import_scan cap seek read start end_ width=Some next -> start<=next<=end_ /\
 (forall k, next<=k*S width <-> start<=k*S width /\ forall i,nth_error (region disk start (end_-start)) i=Some true -> start+i<k*S width).
Proof. intros R H;unfold import_scan;destruct (admitted _ _ _ _) eqn:G;try discriminate;intro E.
 apply admitted_exact in G as (C&B&S&A);split;[eapply aligned_bounds|eapply import_frontier];eauto. Qed.
Corollary admitted_available read seek cap start end_ width : readable read -> seeks seek -> admitted cap start end_ width=true ->
 exists next,import_scan cap seek read start end_ width=Some next.
Proof. intros R S A;unfold import_scan,recover;rewrite A;apply admitted_exact in A as (C&B&_);rewrite (proj2 (Nat.leb_le _ _) B).
 destruct (ranges_available (end_-start) cap seek read start end_ start C R S B ltac:(lia)) as [mark ->];eexists;reflexivity. Qed.

Corollary same_as_full_read disk read seek cap start end_ width next : faithful_read disk read -> faithful_holes disk seek ->
 import_scan cap seek read start end_ width=Some next ->
 next=Abandoned.align_end width (Abandoned.dense (region disk start (end_-start)) start start).
Proof. intros R H;unfold import_scan,recover;destruct (admitted _ _ _ _) eqn:G;try discriminate.
 apply admitted_exact in G as (C&B&_);rewrite (proj2 (Nat.leb_le _ _) B);destruct (scan_ranges _ _ _ _ _ _ _) as [best|] eqn:E;try discriminate.
 intros [= <-]. pose proof (scan_ranges_sound _ _ _ _ _ _ _ _ _ R H C B E) as V.
 now rewrite (proj1 (visits_dense _ _ _ _ _ _ _ _ C V)). Qed.
