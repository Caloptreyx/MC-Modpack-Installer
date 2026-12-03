import { axiosInstance } from '@/api/axios.ts';
import { parseFromApi } from '@/lib/serialization/api-transform.ts';
import { type VerifyAlgorithm, type VerifyUploadResponse, verifyUploadResponseSchema } from '../../lib/schemas.ts';
import { serverModpacksBase } from '../paths.ts';

export default async (
  serverUuid: string,
  file: string,
  algorithm: VerifyAlgorithm,
  expected: string,
): Promise<VerifyUploadResponse> => {
  const { data } = await axiosInstance.post(`${serverModpacksBase(serverUuid)}/verify-upload`, {
    file,
    algorithm,
    expected,
  });
  return parseFromApi(verifyUploadResponseSchema, data);
};
