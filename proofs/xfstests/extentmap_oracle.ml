
(** val negb : bool -> bool **)

let negb = function
| true -> false
| false -> true

(** val length : 'a1 list -> int **)

let rec length = function
| [] -> 0
| _ :: l' -> Stdlib.Int.succ (length l')

(** val app : 'a1 list -> 'a1 list -> 'a1 list **)

let rec app l m =
  match l with
  | [] -> m
  | a :: l1 -> a :: (app l1 m)

(** val add : int -> int -> int **)

let rec add = (+)

module Nat =
 struct
  (** val ltb : int -> int -> bool **)

  let ltb n m =
    (<=) (Stdlib.Int.succ n) m
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val repeat : 'a1 -> int -> 'a1 list **)

let rec repeat x n =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun k -> x :: (repeat x k))
    n

(** val list_eq_dec : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 list -> bool **)

let rec list_eq_dec eq_dec l l' =
  match l with
  | [] -> (match l' with
           | [] -> true
           | _ :: _ -> false)
  | a :: l0 ->
    (match l' with
     | [] -> false
     | a0 :: l1 -> if eq_dec a a0 then list_eq_dec eq_dec l0 l1 else false)

(** val flat_map : ('a1 -> 'a2 list) -> 'a1 list -> 'a2 list **)

let rec flat_map f = function
| [] -> []
| x :: l0 -> app (f x) (flat_map f l0)

(** val fold_left : ('a1 -> 'a2 -> 'a1) -> 'a2 list -> 'a1 -> 'a1 **)

let rec fold_left f l a0 =
  match l with
  | [] -> a0
  | b :: l0 -> fold_left f l0 (f a0 b)

type kind =
| Hole
| Unwritten
| Data

(** val kind_eq : kind -> kind -> bool **)

let kind_eq x y =
  match x with
  | Hole -> (match y with
             | Hole -> true
             | _ -> false)
  | Unwritten -> (match y with
                  | Unwritten -> true
                  | _ -> false)
  | Data -> (match y with
             | Data -> true
             | _ -> false)

type span = { start : int; width : int; class0 : kind }

(** val tiled : int -> int -> span list -> bool **)

let rec tiled cursor limit = function
| [] -> (=) cursor limit
| s :: rest ->
  (&&) ((&&) ((=) s.start cursor) (Nat.ltb 0 s.width))
    (tiled (add cursor s.width) limit rest)

(** val expand : span list -> kind list **)

let expand spans =
  flat_map (fun s -> repeat s.class0 s.width) spans

(** val accepts : kind list -> span list -> bool **)

let accepts expected spans =
  (&&) (tiled 0 (length expected) spans)
    (if list_eq_dec kind_eq (expand spans) expected then true else false)

type action =
| Write
| Reserve
| Zero

(** val update : action -> kind -> kind **)

let update how was =
  match how with
  | Write -> Data
  | Reserve -> (match was with
                | Hole -> Unwritten
                | _ -> was)
  | Zero -> Unwritten

type edit = (action * int) * int

(** val apply_edit : (int -> kind) -> edit -> int -> kind **)

let apply_edit state e i =
  let (p0, n) = e in
  let (how, p) = p0 in
  if (&&) ((<=) p i) (Nat.ltb i (add p n))
  then update how (state i)
  else state i

(** val vacant : int -> kind **)

let vacant _ =
  Hole

(** val edits : edit list list **)

let edits =
  (((Zero, (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: []) :: ((((Write, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))))) :: (((Zero,
    (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: [])) :: ((((Reserve, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))))) :: (((Zero,
    (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: [])) :: ((((Write, (Stdlib.Int.succ (Stdlib.Int.succ 0))),
    (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: (((Zero, (Stdlib.Int.succ 0)),
    (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: [])) :: ((((Reserve,
    (Stdlib.Int.succ (Stdlib.Int.succ 0))), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: (((Zero, (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: [])) :: ((((Write, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: (((Zero, (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: [])) :: ((((Write, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: (((Reserve, (Stdlib.Int.succ (Stdlib.Int.succ 0))),
    (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: (((Zero, (Stdlib.Int.succ 0)),
    (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: []))) :: ((((Reserve, 0),
    (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: (((Zero, (Stdlib.Int.succ 0)),
    (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: [])) :: ((((Reserve, 0),
    (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: (((Write, (Stdlib.Int.succ
    (Stdlib.Int.succ 0))), (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: (((Zero,
    (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: []))) :: ((((Write, (Stdlib.Int.succ (Stdlib.Int.succ 0))),
    (Stdlib.Int.succ 0)) :: (((Zero, (Stdlib.Int.succ 0)), (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0)))) :: [])) :: ((((Reserve, 0),
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))))) :: (((Write, 0), (Stdlib.Int.succ
    (Stdlib.Int.succ 0))) :: (((Write, (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))), (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: (((Zero,
    (Stdlib.Int.succ (Stdlib.Int.succ 0))), (Stdlib.Int.succ 0)) :: (((Zero,
    (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0)))) :: []))))) :: ((((Reserve, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))))) :: (((Write,
    (Stdlib.Int.succ (Stdlib.Int.succ 0))), (Stdlib.Int.succ 0)) :: (((Zero,
    (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0)))) :: []))) :: ((((Reserve, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))))) :: (((Write,
    0), (Stdlib.Int.succ 0)) :: (((Write, (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))), (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: (((Zero,
    (Stdlib.Int.succ 0)), (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0)))) :: [])))) :: ((((Write, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))))) :: (((Zero,
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))), (Stdlib.Int.succ
    (Stdlib.Int.succ 0))) :: [])) :: ((((Write, 0), (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0)))))) :: (((Zero, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: [])) :: ((((Write, 0), (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))))) :: (((Zero, 0),
    (Stdlib.Int.succ (Stdlib.Int.succ 0))) :: [])) :: [])))))))))))))))

(** val sequence :
    bool -> int -> (int -> kind) -> edit list list -> kind list list **)

let rec sequence keep pos old = function
| [] -> []
| ops :: rest ->
  let before =
    if (&&) keep
         (negb
           ((=) pos (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
             (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
             (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
             (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
             (Stdlib.Int.succ (Stdlib.Int.succ 0))))))))))))))))
    then old
    else vacant
  in
  let after = fold_left apply_edit ops before in
  (map after (0 :: ((Stdlib.Int.succ 0) :: ((Stdlib.Int.succ (Stdlib.Int.succ
    0)) :: ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))) :: ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))) :: [])))))) :: (sequence keep (Stdlib.Int.succ pos)
                                            after rest)

(** val phase : bool -> kind list list **)

let phase keep =
  sequence keep (Stdlib.Int.succ 0) vacant edits

(** val row : kind list list list **)

let row =
  (phase false) :: ((phase false) :: ((phase true) :: ((phase true) :: [])))

(** val sector_phase : int -> kind list list -> kind list list **)

let sector_phase block cells =
  app
    (map
      (flat_map (fun k ->
        repeat k (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ
          0))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))
      cells)
    ((repeat Data block) :: [])

(** val sector_plan : int -> kind list list list **)

let sector_plan block =
  map (sector_phase block) row
