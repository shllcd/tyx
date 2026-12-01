use divan::{Bencher, black_box};
use tyx_bench::data::{self, Lcg};
use tyx_bench::model::{Document, DocumentRef, Post, PostRef, User, UserRef};

fn main() {
    divan::main();
}

fn rng() -> Lcg {
    Lcg::new(data::SEED)
}

#[divan::bench(types = [User, Post, Document, Vec<Post>])]
fn encode<T: Sample>(bencher: Bencher) {
    let value = T::sample();
    let mut buf = Vec::new();
    bencher.bench_local(|| {
        buf.clear();
        tyx::encode_into(black_box(&value), &mut buf);
    });
}

#[divan::bench(types = [User, Post, Document, Vec<Post>])]
fn decode<T: Sample>(bencher: Bencher) {
    let bytes = tyx::to_vec(&T::sample());
    bencher.bench_local(|| tyx::from_slice::<T>(black_box(&bytes)).expect("tyx"));
}

#[divan::bench(types = [User, Post, Document, Vec<Post>])]
fn decode_borrowed<T: Sample>(bencher: Bencher) {
    let bytes = tyx::to_vec(&T::sample());
    bencher.bench_local(|| {
        let decoded = tyx::from_slice::<T::Ref<'_>>(black_box(&bytes)).expect("tyx borrowed");
        drop(black_box(decoded));
    });
}

trait Sample: tyx::Encode + for<'de> tyx::Decode<'de> {
    type Ref<'a>: tyx::Decode<'a>;
    fn sample() -> Self;
}

impl Sample for User {
    type Ref<'a> = UserRef<'a>;
    fn sample() -> Self {
        data::user(&mut rng())
    }
}

impl Sample for Post {
    type Ref<'a> = PostRef<'a>;
    fn sample() -> Self {
        data::post(&mut rng())
    }
}

impl Sample for Document {
    type Ref<'a> = DocumentRef<'a>;
    fn sample() -> Self {
        data::document(&mut rng())
    }
}

impl Sample for Vec<Post> {
    type Ref<'a> = Vec<PostRef<'a>>;
    fn sample() -> Self {
        data::batch(&mut rng(), data::BATCH_LEN)
    }
}
